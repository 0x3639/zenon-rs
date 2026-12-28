//! Stage 4 & Stage 4b (`B7 + C3`) — Off-Thread Streaming `ChangesHash` Verification & Strict
//! Lower-Height Ordering Engine (`ARCHITECTURE_UPGRADE_PLAN.md` §6.1).
//!
//! Enforces ALL mandatory C3 invariants:
//! 1. **Strict `< j` ordering:** Nothing for height `j` (error reporting, peer quarantine,
//!    `rejected_candidates` insertion, or Stage-5 flush) is acted upon until ALL lower-height
//!    (`< j`) Stage-4b verdicts have returned `Ok`.
//! 2. **Exact within-height error precedence for height `j`:** Before reporting a post-
//!    `changesHash` error at height `j` (such as `MProducerInvalid` when producer check runs after
//!    `changesHash`), Stage 4 waits for height `j`'s Stage-4b verdict so any `ChangesHash` mismatch
//!    at height `j` takes precedence!
//! 3. **Exact `>= i` rewind + C3 split disposition on mismatch at height `i`:**
//!    - Rolls back `>= i` via `Chain::rollback_to` (unwinding `B_staging` + `SporkIndex` +
//!      `TimestampIndex` + `DelegationIndex` + `ChainCache`), preserving verified prefix `0..i`!
//!    - `AccountBlock.ChangesHash` mismatch -> non-poisoning [`ProtocolError::UncommittedBody`]
//!      (`poisons_candidate_hash() == false`, `quarantines_peer() == true`).
//!    - `Momentum.ChangesHash` mismatch with `!Content.is_empty()` -> non-poisoning
//!      [`ProtocolError::UncommittedBody`] (`poisons_candidate_hash() == false`,
//!      `quarantines_peer() == true` — immune to alternate-valid-signature poisoning!).
//!    - `Momentum.ChangesHash` mismatch with `Content.is_empty()` -> poisoning
//!      [`ProtocolError::SideChainRejected`] wrapping `VerifierError::MChangesHashInvalid`
//!      (`poisons_candidate_hash() == true`, `quarantines_peer() == true`).
//!    - Any other verdict quarantines the peer, and is remembered only if the hash of the momentum
//!      alone decides it (go-zenon-v1 `shouldBlacklistMomentumHash`): a wrong producer is not.
//! 4. **`VmRunPanic`**: never remembered. One of an account-block a user signed is an
//!    [`ProtocolError::UncommittedBody`], one of a contract receive the fault of this node. Any
//!    other panic ends the node.
//! 5. **`ImportDeferred`**: commits verified prefix `0..i` and emits [`PipelineControl::DeferSync`]
//!    without EVER calling `sleep_until` on the Stage 4 OS thread.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use zenon_chain::{Chain, ChainError, InsertGuard};
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Hash, HashHeight};
use zenon_nom::DetailedMomentum;
use zenon_store::Patch;
use zenon_vm::verifier::VerifierError;
use zenon_vm::VmError;

use crate::attribution::decided_by_hash;
use crate::error::ProtocolError;
use crate::pipeline::PipelineControl;
use crate::sidechain_rejection::RejectedCandidates;

/// Distinguishes `AccountBlock.ChangesHash` from `Momentum.ChangesHash` in Stage 4b.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangesHashKind {
    /// Per-account-block `ChangesHash` (excluded from `AccountBlock.compute_hash()`).
    AccountBlock { block_index: usize },
    /// Momentum-level `ChangesHash` (`has_content = !momentum.content.0.is_empty()`).
    Momentum { has_content: bool },
}

/// One Stage-4b hashing job offloaded to the worker pool.
#[derive(Debug, Clone)]
pub struct ChangesHashTask {
    pub batch_index: usize,
    pub momentum_id: HashHeight,
    pub kind: ChangesHashKind,
    pub expected_hash: Hash,
    pub patch: Patch,
}

/// Ordered verdict returned by Stage 4b for a [`ChangesHashTask`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesHashVerdict {
    pub batch_index: usize,
    pub momentum_id: HashHeight,
    pub kind: ChangesHashKind,
    pub expected_hash: Hash,
    pub computed_hash: Hash,
}

impl ChangesHashVerdict {
    #[inline]
    pub fn is_ok(&self) -> bool {
        self.expected_hash == self.computed_hash
    }
}

/// Classifies a Stage-4b `ChangesHash` mismatch under the exact C3 anti-poisoning contract:
///
/// - [`ChangesHashKind::AccountBlock`] -> non-poisoning [`ProtocolError::UncommittedBody`]
///   (`poisons_candidate_hash() == false`, `quarantines_peer() == true`).
/// - [`ChangesHashKind::Momentum { has_content: true }`] -> non-poisoning
///   [`ProtocolError::UncommittedBody`] (`poisons_candidate_hash() == false`,
///   `quarantines_peer() == true`) — prevents alternate-valid-signature poisoning!
/// - [`ChangesHashKind::Momentum { has_content: false }`] -> poisoning
///   [`ProtocolError::SideChainRejected`] wrapping `VerifierError::MChangesHashInvalid`
///   (`poisons_candidate_hash() == true`, `quarantines_peer() == true`).
pub fn classify_stage4b_mismatch(verdict: &ChangesHashVerdict) -> ProtocolError {
    match verdict.kind {
        ChangesHashKind::AccountBlock { .. } => ProtocolError::uncommitted_body(
            verdict.momentum_id,
            ProtocolError::wrap(
                ProtocolError::from(VmError::AutoReceiveChangesHashMismatch),
                format!(
                    "expected {} but got {}",
                    verdict.expected_hash, verdict.computed_hash
                ),
            ),
        ),
        ChangesHashKind::Momentum { has_content: true } => ProtocolError::uncommitted_body(
            verdict.momentum_id,
            ProtocolError::from(VerifierError::MChangesHashInvalid),
        ),
        ChangesHashKind::Momentum { has_content: false } => ProtocolError::side_chain_rejected(
            verdict.momentum_id,
            ProtocolError::from(VerifierError::MChangesHashInvalid),
        ),
    }
}

struct VerifierJob {
    seq: u64,
    task: ChangesHashTask,
}

/// Off-thread Stage-4b worker pool computing `SHA3_256(Patch::dump())` in parallel.
pub struct Stage4bVerifier {
    job_tx: Option<SyncSender<VerifierJob>>,
    out_rx: Receiver<(u64, ChangesHashVerdict)>,
    next_seq: u64,
    pending: usize,
    workers: Vec<JoinHandle<()>>,
}

impl Stage4bVerifier {
    pub fn spawn(num_threads: usize, queue_cap: usize) -> Self {
        let threads = num_threads.max(1);
        let cap = queue_cap.max(threads * 4);
        let (job_tx, job_rx) = mpsc::sync_channel::<VerifierJob>(cap);
        let (out_tx, out_rx) = mpsc::sync_channel::<(u64, ChangesHashVerdict)>(cap);
        let shared_rx = Arc::new(Mutex::with_rank(job_rx, lock_rank::L6));

        let mut workers = Vec::with_capacity(threads);
        for idx in 0..threads {
            let rx = Arc::clone(&shared_rx);
            let tx = out_tx.clone();
            let handle = thread::Builder::new()
                .name(format!("zenon-stage4b-hash-{idx}"))
                .spawn(move || loop {
                    let job = {
                        let guard = rx.lock();
                        guard.recv()
                    };
                    let Ok(job) = job else {
                        break;
                    };
                    let computed_hash = job.task.patch.hash();
                    let verdict = ChangesHashVerdict {
                        batch_index: job.task.batch_index,
                        momentum_id: job.task.momentum_id,
                        kind: job.task.kind,
                        expected_hash: job.task.expected_hash,
                        computed_hash,
                    };
                    if tx.send((job.seq, verdict)).is_err() {
                        break;
                    }
                })
                .expect("spawn Stage-4b ChangesHash worker thread");
            workers.push(handle);
        }

        Self {
            job_tx: Some(job_tx),
            out_rx,
            next_seq: 0,
            pending: 0,
            workers,
        }
    }

    /// Submits one `ChangesHashTask` to the off-thread Stage-4b worker pool.
    pub fn submit(&mut self, task: ChangesHashTask) -> Result<u64, ProtocolError> {
        let seq = self.next_seq;
        let tx = self.job_tx.as_ref().ok_or(ProtocolError::Terminated)?;
        tx.send(VerifierJob { seq, task })
            .map_err(|_| ProtocolError::Terminated)?;
        self.next_seq += 1;
        self.pending += 1;
        Ok(seq)
    }

    /// Drains all in-flight Stage-4b verdicts sorted in exact submission sequence order (`seq`).
    pub fn drain_all_ordered(&mut self) -> Vec<ChangesHashVerdict> {
        let mut by_seq = BTreeMap::new();
        while self.pending > 0 {
            match self.out_rx.recv() {
                Ok((seq, v)) => {
                    by_seq.insert(seq, v);
                    self.pending -= 1;
                }
                Err(_) => break,
            }
        }
        by_seq.into_values().collect()
    }

    pub fn shutdown(mut self) {
        self.job_tx.take();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

impl Drop for Stage4bVerifier {
    fn drop(&mut self) {
        self.job_tx.take();
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

/// Per-item outcome recorded by Stage 4 before Stage-4b ordering reconciliation.
#[derive(Debug, Clone)]
pub enum Stage4ItemOutcome {
    /// Item executed cleanly in Stage 4; awaiting its Stage-4b `ChangesHash` verdict(s).
    Staged,
    /// Item failed a check that runs **before** `changesHash` in `go-zenon`.
    PreChangesHashErr(ProtocolError),
    /// Item failed a check that runs **after** `changesHash` in `go-zenon` (e.g. post-hash check):
    /// Stage 4 MUST wait for height `j`'s Stage-4b verdict before reporting this error!
    PostChangesHashErr(ProtocolError),
}

/// Final reconciled outcome of a Stage-4 + Stage-4b batch after enforcing strict `< j` ordering,
/// wait-before-post-`changesHash` error precedence, and `>= i` rewind/index unwind.
#[derive(Debug, Clone)]
pub struct Stage4BatchOutcome {
    /// Number of verified contiguous momentums committed in prefix `0..committed_prefix`.
    pub committed_prefix: usize,
    /// First failing index `i` (if any) after reconciling Stage 4 + Stage 4b in strict height order.
    pub failed_index: Option<usize>,
    /// Exact Go-parity error at `failed_index` (with C3 `UncommittedBody` vs `SideChainRejected`
    /// vs `VmRunPanic` vs `ImportDeferred`).
    pub error: Option<ProtocolError>,
    /// Control signal to Stage 1 (`DeferSync` or `QuarantinePeer`), if any.
    pub control: Option<PipelineControl>,
}

/// Tracks a batch of staged momentums across Stage 4 + Stage 4b and reconciles them in strict
/// lower-height order (`< j`) with exact `>= i` rewind on Stage-4b mismatch.
pub struct Stage4bBatchTracker {
    verifier: Stage4bVerifier,
}

impl Stage4bBatchTracker {
    pub fn new(threads: usize) -> Self {
        Self {
            verifier: Stage4bVerifier::spawn(threads, 256),
        }
    }

    /// Submits an off-thread `ChangesHash` task for item `batch_index`.
    pub fn submit_hash_check(&mut self, task: ChangesHashTask) -> Result<u64, ProtocolError> {
        self.verifier.submit(task)
    }

    /// Reconciles all pending Stage-4b verdicts against per-item Stage-4 outcomes in strict
    /// ascending index order (`0..items.len()`):
    ///
    /// - Enforces `< j` ordering: the lowest index `i` with ANY error (either Stage-4 pre-hash,
    ///   Stage-4b `ChangesHash` mismatch, or Stage-4 post-hash) wins!
    /// - Enforces within-height precedence: at index `i`, `PreChangesHashErr` beats Stage-4b
    ///   mismatch, and Stage-4b mismatch beats `PostChangesHashErr`!
    /// - When a Stage-4b mismatch (or failure) occurs at index `i` while heights `>= i` were
    ///   already staged on `chain`, rewinds `chain` via `rollback_to(&insert, target_before_i)`
    ///   (unwinding `B_staging` + `SporkIndex` + `TimestampIndex` + `DelegationIndex` +
    ///   `ChainCache`), leaving ONLY the verified prefix `0..i`!
    /// - Updates `rejected` ONLY for a rejection the hash alone decides, as the chain bridge does
    ///   (NEVER on `UncommittedBody` or `ImportDeferred`, nor for a wrong signature or producer,
    ///   nor for a hash that is remembered already, whose hour would begin anew)
    ///   and emits `PipelineControl::DeferSync` or `PipelineControl::QuarantinePeer` cleanly!
    /// - When `flush_if_idle` is `true`, drains storage (`chain.drain_storage()`) after verifying
    ///   prefix `0..committed_prefix`.
    #[allow(clippy::too_many_arguments)]
    pub fn reconcile_and_commit(
        &mut self,
        chain: &Chain,
        insert: &InsertGuard<'_>,
        rejected: &RejectedCandidates,
        base_before_batch: HashHeight,
        items: &[(String, DetailedMomentum, Stage4ItemOutcome)],
        staged_count: usize,
        flush_if_idle: bool,
    ) -> Result<Stage4BatchOutcome, ProtocolError> {
        let verdicts = self.verifier.drain_all_ordered();

        // Find the earliest Stage-4b mismatch per batch_index (preserving account-block before
        // momentum submission order within the same height!).
        let mut first_hash_mismatch: BTreeMap<usize, ChangesHashVerdict> = BTreeMap::new();
        for v in verdicts {
            if !v.is_ok() {
                first_hash_mismatch.entry(v.batch_index).or_insert(v);
            }
        }

        // Scan in strict ascending index order `0..items.len()` (`< j` ordering law!).
        let mut first_failure: Option<(usize, ProtocolError)> = None;
        for (i, (_, _, outcome)) in items.iter().enumerate() {
            match outcome {
                Stage4ItemOutcome::PreChangesHashErr(err) => {
                    // Pre-changesHash errors at height `i` take precedence over height `i`'s
                    // Stage-4b verdict, AFTER all `< i` verdicts passed!
                    first_failure = Some((i, err.clone()));
                    break;
                }
                Stage4ItemOutcome::Staged => {
                    if let Some(mismatch) = first_hash_mismatch.get(&i) {
                        first_failure = Some((i, classify_stage4b_mismatch(mismatch)));
                        break;
                    }
                }
                Stage4ItemOutcome::PostChangesHashErr(err) => {
                    // Wait-before-post-changesHash law: height `i`'s Stage-4b mismatch takes
                    // precedence over a post-changesHash error at height `i`!
                    if let Some(mismatch) = first_hash_mismatch.get(&i) {
                        first_failure = Some((i, classify_stage4b_mismatch(mismatch)));
                    } else {
                        first_failure = Some((i, err.clone()));
                    }
                    break;
                }
            }
        }

        let committed_prefix = match &first_failure {
            Some((fail_idx, _)) => *fail_idx,
            None => staged_count.min(items.len()),
        };

        // Exact `>= i` rewind & index unwind whenever heights `>= committed_prefix` were staged!
        if staged_count > committed_prefix {
            let target = if committed_prefix == 0 {
                base_before_batch
            } else {
                items[committed_prefix - 1].1.momentum.identifier()
            };
            let rewound = chain
                .rollback_to(insert, target)
                .and_then(|()| chain.rollback_cache_to(insert, target));
            if let Err(err) = rewound {
                // Refused momentums are still there, or the cache does not match the chain. The
                // error names what they were refused for as well (go-zenon-v1 `handleChunkErr`).
                let cause = match first_failure {
                    Some((_, refused)) => ChainError::Other(format!("{err}\n{refused}")),
                    None => err,
                };
                return Err(chain.halt(insert, &cause).into());
            }
        }

        // Idle flush: flush ONLY the verified prefix `0..committed_prefix` to Stage 5!
        if flush_if_idle && committed_prefix > 0 {
            chain.drain_storage()?;
        }

        let Some((fail_idx, err)) = first_failure else {
            return Ok(Stage4BatchOutcome {
                committed_prefix,
                failed_index: None,
                error: None,
                control: None,
            });
        };

        let (ref peer, ref detailed, _) = items[fail_idx];
        let control = if let Some(until) = err.import_deferred_until() {
            // Non-blocking ImportDeferred: NEVER sleep on Stage 4 OS thread!
            Some(PipelineControl::DeferSync {
                peer: peer.clone(),
                resume_at: until,
                from_height: detailed.momentum.height,
            })
        } else {
            let poisons = err.poisons_candidate_hash() && decided_by_hash(detailed, &err);
            if poisons {
                rejected.add(detailed.momentum.hash);
            }
            if err.quarantines_peer() {
                Some(PipelineControl::QuarantinePeer {
                    peer: peer.clone(),
                    momentum: detailed.momentum.identifier(),
                    poisons_candidate_hash: poisons,
                    reason: err.clone(),
                })
            } else {
                None
            }
        };

        Ok(Stage4BatchOutcome {
            committed_prefix,
            failed_index: Some(fail_idx),
            error: Some(err),
            control,
        })
    }

    /// Deterministically shuts down the underlying Stage-4b worker threads.
    pub fn shutdown(self) {
        self.verifier.shutdown();
    }
}
