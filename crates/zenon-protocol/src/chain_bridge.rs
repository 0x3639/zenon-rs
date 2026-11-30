//! Protocol-layer bridge between the P2P sync/gossip paths and the dual-ledger
//! chain, consensus, verifier, and VM supervisor (`protocol/chain_bridge.go`).

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::Arc;

use lru::LruCache;
use parking_lot::Mutex;
use tokio::time::{Duration, Instant};
use zenon_chain::store::Momentum as MomentumStore;
use zenon_chain::{Chain, ChainError, InsertGuard, RemovedMomentum};
use zenon_common::db::{patch_hash, Patch};
use zenon_common::logs::targets;
use zenon_common::types::{is_embedded_address, AccountHeader, Address, Hash, HashHeight};
use zenon_consensus::{Consensus, ConsensusVerifier};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
};
use zenon_vm::verifier::{self, Verifier, VerifierError};
use zenon_vm::{Supervisor, VmError, VmExecError};

use crate::clock::{tokio_now, FatalHandler, NowFn};
use crate::error::{
    Error, ImportDeferredError, ERR_BATCH_INCONCLUSIVE, ERR_BATCH_MISPLACED, ERR_BATCH_REJECTED,
};
use crate::interfaces::{ChainManager, InsertChainResult, TxPool};
use crate::sidechain_rejection::{
    candidate_key, fmt_account_header, fmt_hash_height, rememberable, validation_failure,
    BatchRejected, RejectedCandidates, SideChainRejected, ValidationError,
    ERR_SIDE_CHAIN_KNOWN_INVALID, REJECTED_CANDIDATE_CAP, REJECTED_CANDIDATE_TTL,
};

const EMBEDDED_RECEIVE_CACHE_SIZE: usize = 128;
const MAX_CACHED_EMBEDDED_RECEIVE_PATCH_BYTES: usize = 64 * 1024;
const FAR_EMBEDDED_RETRY_COOLDOWN: Duration = Duration::from_secs(30);

/// Bounds how far behind the frontier a peer-gossiped embedded-address block's
/// `MomentumAcknowledged` may sit in [`TxPool::add_account_blocks`]
/// (`maxPeerEmbeddedAckGap`).
///
/// Normal contract receives acknowledge the send's confirmation momentum
/// immediately (gap 0-2, well inside the 360-momentum near-cache window).
/// Refusing peer gossip at or beyond this gap prevents repeated deep historical
/// rollback replays under the chain insert lock while local pillar generation
/// and signed-momentum import remain unrestricted.
pub const MAX_PEER_EMBEDDED_ACK_GAP: u64 = 360;

/// Maximum side-chain rollback depth admitted automatically by `insert_chain`.
const MAX_SIDE_CHAIN_ROLLBACK_DEPTH: u64 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EmbeddedReceiveBoundKey {
    frontier: HashHeight,
    address: Address,
    previous: HashHeight,
    ack: HashHeight,
    from_block_hash: Hash,
    momentum_height: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EmbeddedReceivePatchKey {
    bound: EmbeddedReceiveBoundKey,
    prev_patch_hash: Hash,
    changes_hash: Hash,
    hash: Hash,
}

#[derive(Clone, Debug, Default)]
struct EmbeddedReceiveBoundEntry {
    has_deterministic: bool,
    changes_hash: Hash,
    hash: Hash,
    retry_after: Option<Instant>,
    has_soft_mismatch: bool,
    soft_changes_hash: Hash,
    soft_hash: Hash,
    soft_retry_after: Option<Instant>,
}

struct EmbeddedReceiveCacheInner {
    bounds: LruCache<EmbeddedReceiveBoundKey, EmbeddedReceiveBoundEntry>,
    patches: LruCache<EmbeddedReceivePatchKey, Vec<u8>>,
    max_patch_bytes: usize,
    retry_cooldown: Duration,
    now: NowFn,
}

/// Bounds repeated historical reconstruction for the same canonical predecessor
/// and embedded `ContractReceive` when a peer delivers distinct invalid
/// variants (e.g. mutated `ChangesHash`) of a signed momentum, including
/// failed-execution receipts and oversized patches (`embeddedReceiveCache`).
///
/// Reconstruction bounds are keyed without `prev_patch_hash` so unhashed
/// predecessor variations (such as pre-renewal plasma fields on an earlier
/// receive in the same momentum) cannot bypass the bound, while reusable patch
/// dumps are keyed separately with `prev_patch_hash` and exact block/changes
/// hashes.
///
/// Lock discipline: `inner` is a leaf mutex held ONLY for LRU/config lookups,
/// never across VM execution, clock callbacks, or chain insertion.
struct EmbeddedReceiveCache {
    inner: Mutex<EmbeddedReceiveCacheInner>,
}

impl EmbeddedReceiveCache {
    fn new(size: usize, now: NowFn) -> Self {
        let cap = NonZeroUsize::new(size.max(1)).expect("nonzero cache size");
        Self {
            inner: Mutex::new(EmbeddedReceiveCacheInner {
                bounds: LruCache::new(cap),
                patches: LruCache::new(cap),
                max_patch_bytes: MAX_CACHED_EMBEDDED_RECEIVE_PATCH_BYTES,
                retry_cooldown: FAR_EMBEDDED_RETRY_COOLDOWN,
                now,
            }),
        }
    }

    fn current_time(&self) -> Instant {
        let fn_now = Arc::clone(&self.inner.lock().now);
        fn_now()
    }

    fn limits(&self) -> (usize, Duration, Instant) {
        let (max_patch_bytes, retry_cooldown, fn_now) = {
            let guard = self.inner.lock();
            (
                guard.max_patch_bytes,
                guard.retry_cooldown,
                Arc::clone(&guard.now),
            )
        };
        (max_patch_bytes, retry_cooldown, fn_now())
    }

    fn get_bound(&self, key: &EmbeddedReceiveBoundKey) -> Option<EmbeddedReceiveBoundEntry> {
        self.inner.lock().bounds.get(key).cloned()
    }

    fn put_bound(&self, key: EmbeddedReceiveBoundKey, entry: EmbeddedReceiveBoundEntry) {
        self.inner.lock().bounds.put(key, entry);
    }

    fn get_patch(&self, key: &EmbeddedReceivePatchKey) -> Option<Vec<u8>> {
        self.inner.lock().patches.get(key).cloned()
    }

    fn put_patch(&self, key: EmbeddedReceivePatchKey, dump: Vec<u8>) {
        self.inner.lock().patches.put(key, dump);
    }

    fn arm_reconstruction_cooldown(&self, keys: &[EmbeddedReceiveBoundKey]) {
        if keys.is_empty() {
            return;
        }
        let (_, cooldown, now) = self.limits();
        let retry_after = now + cooldown;
        let mut guard = self.inner.lock();
        for key in keys {
            if let Some(entry) = guard.bounds.get_mut(key) {
                entry.retry_after = Some(retry_after);
            }
        }
    }

    fn configure_for_test(&self, max_patch_bytes: usize, cooldown: Duration, now: NowFn) {
        let mut guard = self.inner.lock();
        guard.max_patch_bytes = max_patch_bytes;
        guard.retry_cooldown = cooldown;
        guard.now = now;
    }
}

/// Concrete [`crate::interfaces::ChainBridge`] implementation
/// (`protocol.chainBridge`).
///
/// Reads are answered from the frontier momentum store; insertions
/// ([`TxPool::add_account_blocks`], [`ChainManager::insert_chain`],
/// [`ChainManager::insert_chain_moved`]) apply blocks through the supervisor
/// and commit them while holding the chain insert lock. `insert_chain` also
/// rolls the chain back by up to 30 momentums when a longer side-chain arrives.
#[derive(Clone)]
pub struct ChainBridgeImpl {
    chain: Arc<dyn Chain>,
    consensus: Arc<dyn ConsensusVerifier>,
    verifier: Arc<dyn Verifier>,
    supervisor: Arc<Supervisor>,
    fatal: FatalHandler,
    /// Remembers momentums refused on a consensus check, on the side-chain or
    /// the extension path, so a later batch carrying one is refused before any
    /// rollback and before any content is applied.
    rejected: Arc<RejectedCandidates>,
    embedded_receives: Arc<EmbeddedReceiveCache>,
}

/// Constructs the [`ChainBridgeImpl`] used by the protocol layer
/// (`protocol.NewChainBridge`).
pub fn new_chain_bridge(
    chain: Arc<dyn Chain>,
    consensus: Arc<dyn Consensus>,
    verifier: Arc<dyn Verifier>,
    supervisor: Arc<Supervisor>,
    fatal: FatalHandler,
) -> ChainBridgeImpl {
    new_chain_bridge_with_clock(
        chain,
        consensus as Arc<dyn ConsensusVerifier>,
        verifier,
        supervisor,
        fatal,
        tokio_now(),
    )
}

/// Constructs a [`ChainBridgeImpl`] with an explicit [`ConsensusVerifier`] and
/// per-instance monotonic clock (`NowFn`) for deterministic tests.
pub fn new_chain_bridge_with_clock(
    chain: Arc<dyn Chain>,
    consensus: Arc<dyn ConsensusVerifier>,
    verifier: Arc<dyn Verifier>,
    supervisor: Arc<Supervisor>,
    fatal: FatalHandler,
    now: NowFn,
) -> ChainBridgeImpl {
    ChainBridgeImpl {
        chain,
        consensus,
        verifier,
        supervisor,
        fatal,
        rejected: Arc::new(RejectedCandidates::new(
            REJECTED_CANDIDATE_TTL,
            REJECTED_CANDIDATE_CAP,
            Arc::clone(&now),
        )),
        embedded_receives: Arc::new(EmbeddedReceiveCache::new(EMBEDDED_RECEIVE_CACHE_SIZE, now)),
    }
}

impl ChainBridgeImpl {
    /// Overrides the bridge's embedded-receive cache patch limit, retry
    /// cooldown, and clock for deterministic tests
    /// (`ConfigureEmbeddedReceiveCacheForTest`).
    pub fn configure_embedded_receive_cache_for_test(
        &self,
        max_patch_bytes: usize,
        cooldown: Duration,
        now: NowFn,
    ) {
        self.embedded_receives
            .configure_for_test(max_patch_bytes, cooldown, now);
    }

    pub(crate) fn rollback_side_chain(
        &self,
        insert: &InsertGuard<'_>,
        identifier: HashHeight,
    ) -> Result<(), ChainError> {
        self.chain.rollback_to(insert, identifier)?;
        if let Err(err) = self.chain.rollback_cache_to(insert, identifier) {
            return Err(ChainError::CanonicalStateUncertain {
                cause: Box::new(ChainError::Other(format!(
                    "canonical chain rolled back to {} but cache rollback failed",
                    fmt_hash_height(identifier)
                ))),
                rollback_err: Box::new(err),
            });
        }
        Ok(())
    }

    /// Reports whether the account pool's frontier chain already contains this
    /// exact block. A pool copy that matches by identifier but not by bytes
    /// must not be reused, because the stored bytes feed into the momentum
    /// changes-hash and the momentum was built from the copy passed in here.
    fn pool_holds_same_bytes(&self, block: &AccountBlock) -> bool {
        let store = self.chain.get_frontier_account_store(block.address);
        match store.by_height(block.height) {
            Ok(Some(stored)) => stored.equal_bytes(block),
            _ => false,
        }
    }

    fn remembered(&self, detailed: &DetailedMomentum) -> bool {
        candidate_key(detailed).is_some_and(|key| self.rejected.has(key))
    }

    fn first_remembered(&self, momentums: &[Arc<DetailedMomentum>]) -> Option<usize> {
        for (index, detailed) in momentums.iter().enumerate() {
            if self.remembered(detailed) {
                tracing::info!(
                    target: targets::PROTOCOL,
                    momentum_identifier = ?detailed.momentum.identifier(),
                    "batch carries a momentum rejected earlier, refusing before applying it"
                );
                return Some(index);
            }
        }
        None
    }

    fn reject(&self, detailed: &DetailedMomentum, cause: Error) -> Error {
        reject_with(&self.rejected, detailed, cause)
    }

    fn reject_if_validation(&self, detailed: &DetailedMomentum, err: Error) -> Error {
        reject_if_validation_with(&self.rejected, detailed, err)
    }

    fn insert_chain_inner(
        &self,
        momentums: &[Arc<DetailedMomentum>],
        track_moved: bool,
    ) -> (usize, bool, Option<Error>) {
        // Cheap structural check on peer-supplied data before anything below
        // indexes or dereferences it, before anything is sized from it, before
        // any rollback and before any pool state is touched.
        if momentums.is_empty() {
            return (0, false, Some(Error::msg("no momentums to insert")));
        }
        for (index, detailed) in momentums.iter().enumerate() {
            if let Err(err) = validate_prefetched_blocks(detailed) {
                tracing::error!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    index = index,
                    "malformed prefetched account-blocks"
                );
                return (index, false, Some(err));
            }
        }

        // Every candidate must extend the one before it.
        let batch = momentums;
        for index in 1..momentums.len() {
            if momentums[index].momentum.previous() != momentums[index - 1].momentum.identifier() {
                tracing::error!(
                    target: targets::PROTOCOL,
                    index = index,
                    momentum_identifier = ?momentums[index].momentum.identifier(),
                    previous = ?momentums[index].momentum.previous(),
                    preceding = ?momentums[index - 1].momentum.identifier(),
                    "momentums to insert do not chain"
                );
                let (idx, err) = refuse_batch(
                    batch,
                    index,
                    BatchRejected {
                        verdict: &ERR_BATCH_REJECTED,
                        cause: Error::msg(format!(
                            "momentums to insert do not chain: {} does not extend {}",
                            fmt_hash_height(momentums[index].momentum.identifier()),
                            fmt_hash_height(momentums[index - 1].momentum.identifier()),
                        )),
                    },
                );
                return (idx, false, Some(err));
            }
        }

        let a = &momentums[0];
        let b = &momentums[momentums.len() - 1];
        tracing::info!(
            target: targets::PROTOCOL,
            num_momentums = momentums.len(),
            start_identifier = ?a.momentum.identifier(),
            end_identifier = ?b.momentum.identifier(),
            "start inserting chain"
        );
        let insert = self.chain.acquire_insert(&format!(
            "Insert momentums in chain-bridge. Start-identifier:{} End-identifier:{}",
            fmt_hash_height(a.momentum.identifier()),
            fmt_hash_height(b.momentum.identifier()),
        ));

        let Some(store) = self.chain.get_frontier_momentum_store() else {
            drop(insert);
            return (
                0,
                false,
                Some(Error::msg("frontier momentum store missing")),
            );
        };
        let before = store.identifier();

        let (idx, err) = self.insert_chain_locked(&insert, batch, &store);

        // Read under the insert lock before releasing it so the frontier
        // comparison is attributable to this call alone.
        let moved = if track_moved {
            self.chain
                .get_frontier_momentum_store()
                .is_some_and(|s| s.identifier() != before)
        } else {
            false
        };
        drop(insert);
        (idx, moved, err)
    }

    fn insert_chain_locked(
        &self,
        insert: &InsertGuard<'_>,
        batch: &[Arc<DetailedMomentum>],
        store: &Arc<dyn MomentumStore>,
    ) -> (usize, Option<Error>) {
        // Remove momentums which we already have.
        let mut start = 0usize;
        while start < batch.len() {
            let our = match store.get_momentum_by_height(batch[start].momentum.height) {
                Ok(m) => m,
                Err(err) => {
                    tracing::info!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        "failed to get momentum by height"
                    );
                    return (start, Some(Error::from(err)));
                }
            };
            let Some(our) = our else {
                break;
            };
            if our.hash != batch[start].momentum.hash {
                break;
            }
            start += 1;
        }

        // Nothing to add, all momentums are already inserted.
        if start == batch.len() {
            tracing::info!(
                target: targets::PROTOCOL,
                "nothing to insert. All momentums already inserted"
            );
            return (0, None);
        }
        let momentums = &batch[start..];

        // Refuse any batch carrying a candidate this node already rejected on a
        // consensus check before removing or applying anything.
        if let Some(index) = self.first_remembered(momentums) {
            return (
                index + start,
                Some(self.reject(
                    &momentums[index],
                    Error::sentinel(&ERR_SIDE_CHAIN_KNOWN_INVALID),
                )),
            );
        }

        let head = &momentums[0].momentum;
        let tail = &momentums[momentums.len() - 1].momentum;
        let our_frontier = match store.get_frontier_momentum() {
            Ok(Some(m)) => m,
            Ok(None) => return (0, Some(Error::msg("frontier momentum missing"))),
            Err(err) => return (0, Some(Error::from(err))),
        };

        // Side-chain path: check if it should replace our chain and rollback for insertion.
        if head.previous() != our_frontier.identifier() {
            let target = if head.height == 0 {
                None
            } else {
                match store.get_momentum_by_height(head.height - 1) {
                    Ok(m) => m,
                    Err(err) => return (0, Some(Error::from(err))),
                }
            };
            let Some(target) = target else {
                let (idx, err) = refuse_batch(
                    batch,
                    start,
                    BatchRejected {
                        verdict: &ERR_BATCH_MISPLACED,
                        cause: Error::msg(format!(
                            "can't link momentums to insert. No momentum at height {} to link head {} (frontier {})",
                            head.height.wrapping_sub(1),
                            fmt_hash_height(head.identifier()),
                            fmt_hash_height(our_frontier.identifier()),
                        )),
                    },
                );
                return (idx, Some(err));
            };
            if target.identifier() != head.previous() {
                tracing::error!(target: targets::PROTOCOL, "can't link momentums to insert");
                let (idx, err) = refuse_batch(
                    batch,
                    start,
                    BatchRejected {
                        verdict: &ERR_BATCH_MISPLACED,
                        cause: Error::msg(format!(
                            "can't link momentums to insert. First momentum Prev is {} but he have {}",
                            fmt_hash_height(head.previous()),
                            fmt_hash_height(target.identifier()),
                        )),
                    },
                );
                return (idx, Some(err));
            }

            // Check that the distance allows rollback (cap: 30 momentums).
            if our_frontier.height.saturating_sub(target.height) > MAX_SIDE_CHAIN_ROLLBACK_DEPTH {
                let (idx, err) = refuse_batch(
                    batch,
                    start,
                    BatchRejected {
                        verdict: &ERR_BATCH_MISPLACED,
                        cause: Error::msg(format!(
                            "can't rollback to {}. Too far. Frontier is {}. Wanted to be able to insert {}",
                            fmt_hash_height(target.identifier()),
                            fmt_hash_height(our_frontier.identifier()),
                            fmt_hash_height(head.identifier()),
                        )),
                    },
                );
                return (idx, Some(err));
            }

            // Check that current tail is longer than frontier.
            if tail.height <= our_frontier.height {
                let (idx, err) = refuse_batch(
                    batch,
                    start,
                    BatchRejected {
                        verdict: &ERR_BATCH_INCONCLUSIVE,
                        cause: Error::msg("won't insert side-chain which is not longer"),
                    },
                );
                return (idx, Some(err));
            }

            // Pre-rollback consensus checks:
            // 1. Every candidate must be internally consistent.
            for (index, detailed) in momentums.iter().enumerate() {
                if let Err(err) = verifier::momentum_static(Some(&detailed.momentum)) {
                    tracing::info!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        momentum_identifier = ?detailed.momentum.identifier(),
                        "side-chain momentum failed static verification"
                    );
                    return (
                        index + start,
                        Some(
                            self.reject_if_validation(
                                detailed,
                                validation_failure(Error::from(err)),
                            ),
                        ),
                    );
                }
            }
            // 2. Head state-dependent checks against the store at target.
            if let Err(err) = self.verifier.momentum(&momentums[0]) {
                tracing::info!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    momentum_identifier = ?head.identifier(),
                    "side-chain head failed verification"
                );
                return (
                    start,
                    Some(
                        self.reject_if_validation(
                            &momentums[0],
                            validation_failure(Error::from(err)),
                        ),
                    ),
                );
            }
            // 3. Head producer check against the election at target.
            match self
                .consensus
                .verify_momentum_producer_at(target.identifier(), head)
            {
                Err(err) => {
                    tracing::info!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        momentum_identifier = ?head.identifier(),
                        "side-chain head producer check failed"
                    );
                    return (start, Some(Error::from(verifier::internal_error(err))));
                }
                Ok(false) => {
                    tracing::info!(
                        target: targets::PROTOCOL,
                        momentum_identifier = ?head.identifier(),
                        producer = %head.producer(),
                        "side-chain head not signed by the elected producer"
                    );
                    return (
                        start,
                        Some(
                            self.reject(
                                &momentums[0],
                                Error::from(VerifierError::MProducerInvalid),
                            ),
                        ),
                    );
                }
                Ok(true) => {}
            }

            // Capture branch above target and snapshot all pending uncommitted accounts.
            let removed = match self.chain.capture_branch_above(insert, target.identifier()) {
                Ok(r) => r,
                Err(err) => {
                    return (
                        0,
                        Some(Error::msg(format!(
                            "unable to capture branch above {} for rollback. Reason:{}",
                            fmt_hash_height(target.identifier()),
                            err,
                        ))),
                    );
                }
            };
            let pending = self.chain.get_all_uncommitted_account_blocks();
            let pending_addresses: Vec<Address> = pending.iter().map(|b| b.address).collect();
            let pending_snapshot = self.chain.snapshot_uncommitted(insert, &pending_addresses);

            if let Err(err) = self.rollback_side_chain(insert, target.identifier()) {
                if err.is_canonical_state_uncertain() {
                    let proto_err = Error::from(err);
                    tracing::error!(
                        target: targets::PROTOCOL,
                        reason = %proto_err,
                        target = ?target.identifier(),
                        "chain state uncertain after failed side-chain rollback, can't continue"
                    );
                    (self.fatal)(
                        "chain state uncertain after failed side-chain rollback, can't continue",
                        &proto_err,
                    );
                    return (0, Some(proto_err));
                }
                return (
                    0,
                    Some(Error::msg(format!(
                        "unable to rollback to {}. Reason:{}",
                        fmt_hash_height(target.identifier()),
                        err,
                    ))),
                );
            }

            let (failed, committed, err) = self.insert_momentums(insert, momentums);
            if let Some(err) = err {
                if committed > removed.len() {
                    tracing::info!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        target = ?target.identifier(),
                        num_applied = committed,
                        num_removed = removed.len(),
                        "side-chain replacement failed after exceeding the removed branch, keeping the applied prefix"
                    );
                    return (
                        failed + start,
                        Some(self.reject_if_validation(&momentums[failed], err)),
                    );
                }
                tracing::info!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    target = ?target.identifier(),
                    num_momentums = removed.len(),
                    "side-chain replacement failed, restoring original branch"
                );
                if let Err(restore_err) = self.restore_branch(insert, target.identifier(), &removed)
                {
                    tracing::error!(
                        target: targets::PROTOCOL,
                        reason = %restore_err,
                        cause = %err,
                        target = ?target.identifier(),
                        "chain state uncertain after failed side-chain restore, can't continue"
                    );
                    (self.fatal)(
                        "chain state uncertain after failed side-chain restore, can't continue",
                        &restore_err,
                    );
                    return (failed + start, Some(restore_err));
                }
                if let Err(restore_err) = self
                    .chain
                    .restore_uncommitted(insert, Some(pending_snapshot))
                {
                    tracing::error!(
                        target: targets::PROTOCOL,
                        reason = %restore_err,
                        cause = %err,
                        target = ?target.identifier(),
                        "error while restoring account-pool after rejected side-chain"
                    );
                }
                return (
                    failed + start,
                    Some(self.reject_if_validation(&momentums[failed], err)),
                );
            }
            return (0, None);
        }

        // Extension path.
        let (failed, _committed, err) = self.insert_momentums(insert, momentums);
        if let Some(err) = err {
            return (
                failed + start,
                Some(self.reject_if_validation(&momentums[failed], err)),
            );
        }
        (0, None)
    }

    /// Drops whatever replaced the branch above `target` and puts the captured
    /// momentums back, in order, with their cache state (`restoreBranch`).
    fn restore_branch(
        &self,
        insert: &InsertGuard<'_>,
        target: HashHeight,
        removed: &[RemovedMomentum],
    ) -> Result<(), Error> {
        self.rollback_side_chain(insert, target)
            .map_err(Error::from)?;
        for momentum in removed {
            if let Err(err) =
                self.chain
                    .update_cache(insert, &momentum.detailed, Some(&momentum.changes))
            {
                return Err(Error::msg(format!(
                    "unable to restore cache for {}. Reason:{}",
                    fmt_hash_height(momentum.detailed.momentum.identifier()),
                    err
                )));
            }
            let transaction = MomentumTransaction::new(
                momentum.detailed.momentum.clone(),
                momentum.changes.clone(),
            );
            if let Err(err) = self.chain.add_momentum_transaction(insert, transaction) {
                return Err(Error::msg(format!(
                    "unable to restore momentum {}. Reason:{}",
                    fmt_hash_height(momentum.detailed.momentum.identifier()),
                    err
                )));
            }
        }
        Ok(())
    }

    /// Applies and commits momentums one by one. On error, returns
    /// `(failed, committed, Some(err))`.
    fn insert_momentums(
        &self,
        insert: &InsertGuard<'_>,
        momentums: &[Arc<DetailedMomentum>],
    ) -> (usize, usize, Option<Error>) {
        for (index, supplied) in momentums.iter().enumerate() {
            let Some(frontier_store) = self.chain.get_frontier_momentum_store() else {
                return (
                    index,
                    index,
                    Some(Error::msg("frontier momentum store missing")),
                );
            };
            let max_content = match verifier::max_momentum_content_with_params(
                &*frontier_store,
                self.supervisor.params(),
            ) {
                Ok(max) => max,
                Err(err) => return (index, index, Some(Error::from(err))),
            };
            if (supplied.account_blocks.len() as u64) > max_content {
                tracing::info!(
                    target: targets::PROTOCOL,
                    num_blocks = supplied.account_blocks.len(),
                    max = max_content,
                    momentum_identifier = ?supplied.momentum.identifier(),
                    "refusing momentum with too many account-blocks"
                );
                return (
                    index,
                    index,
                    Some(validation_failure(Error::from(
                        VerifierError::MContentTooBig,
                    ))),
                );
            }

            // Work on a private copy of the momentum so populating cached
            // fields cannot race with concurrent broadcasters.
            let mut candidate = supplied.momentum.clone();
            candidate.ensure_cache();
            if let Err(err) = verifier::momentum_static(Some(&candidate)) {
                tracing::info!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    momentum_identifier = ?candidate.identifier(),
                    "momentum failed static verification"
                );
                return (index, index, Some(validation_failure(Error::from(err))));
            }
            if let Err(err) = verifier::momentum_timestamp_at(
                &candidate,
                &*frontier_store,
                self.supervisor.params().clock.now(),
            ) {
                return (index, index, Some(validation_failure(Error::from(err))));
            }
            match self.consensus.verify_momentum_producer(&candidate) {
                Err(err) => {
                    tracing::info!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        momentum_identifier = ?candidate.identifier(),
                        "momentum producer check failed"
                    );
                    return (
                        index,
                        index,
                        Some(Error::from(verifier::internal_error(err))),
                    );
                }
                Ok(false) => {
                    tracing::info!(
                        target: targets::PROTOCOL,
                        momentum_identifier = ?candidate.identifier(),
                        producer = %candidate.producer(),
                        "momentum not signed by the elected producer"
                    );
                    return (
                        index,
                        index,
                        Some(validation_failure(Error::from(
                            VerifierError::MProducerInvalid,
                        ))),
                    );
                }
                Ok(true) => {}
            }

            let mut detailed = DetailedMomentum {
                momentum: candidate,
                account_blocks: copy_account_blocks(&supplied.account_blocks),
            };

            let snapshot = self
                .chain
                .snapshot_uncommitted(insert, &momentum_addresses(&detailed));
            let frontier_before = frontier_store.identifier();
            if let Err(err) = self.insert_momentum(insert, &mut detailed, frontier_before) {
                if self
                    .chain
                    .get_frontier_momentum_store()
                    .is_some_and(|s| s.identifier() != frontier_before)
                {
                    tracing::error!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        momentum_identifier = ?detailed.momentum.identifier(),
                        "momentum committed despite insert error; not restoring account-pool"
                    );
                    return (index, index + 1, Some(err));
                }
                if let Err(restore_err) = self.chain.restore_uncommitted(insert, Some(snapshot)) {
                    tracing::error!(
                        target: targets::PROTOCOL,
                        reason = %restore_err,
                        momentum_identifier = ?detailed.momentum.identifier(),
                        "error while restoring account-pool after failed momentum"
                    );
                }
                return (index, index, Some(err));
            }
        }
        (0, momentums.len(), None)
    }

    /// Applies the momentum's blocks to the pool, then validates and commits
    /// the momentum with its cache state (`insertMomentum`).
    fn insert_momentum(
        &self,
        insert: &InsertGuard<'_>,
        detailed: &mut DetailedMomentum,
        frontier_before: HashHeight,
    ) -> Result<(), Error> {
        // Verify every prefetched account block's body commitment matches its
        // declared hash before executing any block in the momentum.
        let renewal_start = self
            .supervisor
            .params()
            .community_spork_address_renewal_start_height;
        let contract_receive_rules = detailed.momentum.height >= renewal_start;
        let mut historical_descendants: HashSet<AccountHeader> = HashSet::new();
        for block in &detailed.account_blocks {
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            if block.hash.is_zero() {
                return Err(validation_failure(Error::from(
                    VerifierError::AbHashMissing,
                )));
            }
            if block.compute_hash() != block.hash {
                return Err(validation_failure(Error::from(
                    VerifierError::AbHashInvalid,
                )));
            }
            if !contract_receive_rules
                && block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE
                && !block.descendant_blocks.is_empty()
            {
                for d in &block.descendant_blocks.0 {
                    if d.block_type == BLOCK_TYPE_CONTRACT_SEND && d.address == block.address {
                        historical_descendants.insert(d.header());
                    }
                }
            }
        }
        for block in &detailed.account_blocks {
            if block.block_type != BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            if block.hash.is_zero() {
                return Err(validation_failure(Error::from(
                    VerifierError::AbHashMissing,
                )));
            }
            if !contract_receive_rules && historical_descendants.contains(&block.header()) {
                continue;
            }
            if block.compute_hash() != block.hash {
                return Err(validation_failure(Error::from(
                    VerifierError::AbHashInvalid,
                )));
            }
        }

        let mut reconstructed_far_keys: Vec<EmbeddedReceiveBoundKey> = Vec::new();
        let res = self.insert_momentum_body(
            insert,
            detailed,
            frontier_before,
            &mut reconstructed_far_keys,
        );
        if res.is_err() && !reconstructed_far_keys.is_empty() {
            self.embedded_receives
                .arm_reconstruction_cooldown(&reconstructed_far_keys);
        }
        res
    }

    fn insert_momentum_body(
        &self,
        insert: &InsertGuard<'_>,
        detailed: &mut DetailedMomentum,
        frontier_before: HashHeight,
        reconstructed_far_keys: &mut Vec<EmbeddedReceiveBoundKey>,
    ) -> Result<(), Error> {
        let momentum_height = detailed.momentum.height;
        for block in &mut detailed.account_blocks {
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            if self.pool_holds_same_bytes(block) {
                continue;
            }

            let mut transaction: Option<AccountBlockTransaction> = None;
            let use_cache = block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE;
            let is_far = frontier_before.height > block.momentum_acknowledged.height
                && frontier_before.height - block.momentum_acknowledged.height
                    >= MAX_PEER_EMBEDDED_ACK_GAP;

            let mut bound_key: Option<EmbeddedReceiveBoundKey> = None;
            let mut patch_key: Option<EmbeddedReceivePatchKey> = None;

            if use_cache {
                let prev_patch_hash = self
                    .chain
                    .get_patch(block.address, block.previous())
                    .map(|p| patch_hash(&p))
                    .unwrap_or(Hash::ZERO);
                let bk = EmbeddedReceiveBoundKey {
                    frontier: frontier_before,
                    address: block.address,
                    previous: block.previous(),
                    ack: block.momentum_acknowledged,
                    from_block_hash: block.from_block_hash,
                    momentum_height,
                };
                let pk = EmbeddedReceivePatchKey {
                    bound: bk,
                    prev_patch_hash,
                    changes_hash: block.changes_hash,
                    hash: block.hash,
                };
                bound_key = Some(bk);
                patch_key = Some(pk);

                if let Some(entry) = self.embedded_receives.get_bound(&bk) {
                    let now = self.embedded_receives.current_time();
                    if entry.has_deterministic {
                        if block.changes_hash != entry.changes_hash {
                            let err = Error::wrap(
                                Error::foreign(VmError::AutoReceiveChangesHashMismatch),
                                format!(
                                    "expected {} but got {}",
                                    entry.changes_hash, block.changes_hash
                                ),
                            );
                            tracing::error!(
                                target: targets::PROTOCOL,
                                reason = %err,
                                account_block_header = ?block.header(),
                                "error while applying account-block"
                            );
                            return Err(validation_failure(err));
                        }
                        if block.hash != entry.hash {
                            let err = Error::wrap(
                                Error::foreign(VmError::AutoReceiveHashMismatch),
                                format!("expected {} but got {}", entry.hash, block.hash),
                            );
                            tracing::error!(
                                target: targets::PROTOCOL,
                                reason = %err,
                                account_block_header = ?block.header(),
                                "error while applying account-block"
                            );
                            return Err(validation_failure(err));
                        }
                    } else if entry.has_soft_mismatch {
                        if let Some(soft_retry_after) = entry.soft_retry_after {
                            if now < soft_retry_after
                                && (block.changes_hash != entry.soft_changes_hash
                                    || block.hash != entry.soft_hash)
                            {
                                let cause = Error::msg(format!(
                                    "deferring repeated historical reconstruction for failed embedded receive {} until {:?}",
                                    fmt_account_header(block.header()),
                                    soft_retry_after
                                ));
                                tracing::info!(
                                    target: targets::PROTOCOL,
                                    account_block_header = ?block.header(),
                                    retry_after = ?soft_retry_after,
                                    "deferring repeated historical reconstruction for failed embedded receive"
                                );
                                return Err(Error::new(ImportDeferredError {
                                    retry_after: soft_retry_after,
                                    cause: Some(cause),
                                }));
                            }
                        }
                    }

                    if let Some(dump) = self.embedded_receives.get_patch(&pk) {
                        if let Err(err) = self
                            .supervisor
                            .verify_block_in_momentum(block, momentum_height)
                        {
                            tracing::error!(
                                target: targets::PROTOCOL,
                                reason = %err,
                                account_block_header = ?block.header(),
                                "error while applying account-block"
                            );
                            return Err(validation_failure(vm_exec_error_to_proto(err)));
                        }
                        if let Ok(patch) = Patch::from_dump(&dump) {
                            transaction = Some(AccountBlockTransaction {
                                block: block.clone(),
                                changes: Some(patch),
                            });
                        }
                    } else if let Some(retry_after) = entry.retry_after {
                        if now < retry_after {
                            let cause = Error::msg(format!(
                                "deferring repeated historical reconstruction for embedded receive {} until {:?}",
                                fmt_account_header(block.header()),
                                retry_after
                            ));
                            tracing::info!(
                                target: targets::PROTOCOL,
                                account_block_header = ?block.header(),
                                retry_after = ?retry_after,
                                "deferring repeated historical reconstruction for embedded receive"
                            );
                            return Err(Error::new(ImportDeferredError {
                                retry_after,
                                cause: Some(cause),
                            }));
                        }
                    }
                }
            }

            let tx = match transaction {
                Some(tx) => tx,
                None => {
                    let (tx, method_failed) = match self
                        .supervisor
                        .apply_block_in_momentum_status(block, momentum_height)
                    {
                        Ok(res) => res,
                        Err(err) => {
                            if let Some(bk) = bound_key {
                                if let Some(mismatch) = err.as_auto_receive_mismatch() {
                                    self.embedded_receives.put_bound(
                                        bk,
                                        EmbeddedReceiveBoundEntry {
                                            has_deterministic: true,
                                            changes_hash: mismatch.expected_changes_hash,
                                            hash: mismatch.expected_hash,
                                            ..EmbeddedReceiveBoundEntry::default()
                                        },
                                    );
                                } else if is_far {
                                    if let Some(failed_mismatch) =
                                        err.as_auto_receive_failed_generation_mismatch()
                                    {
                                        let (_, cooldown, now) = self.embedded_receives.limits();
                                        self.embedded_receives.put_bound(
                                            bk,
                                            EmbeddedReceiveBoundEntry {
                                                has_soft_mismatch: true,
                                                soft_changes_hash: failed_mismatch
                                                    .expected_changes_hash,
                                                soft_hash: failed_mismatch.expected_hash,
                                                soft_retry_after: Some(now + cooldown),
                                                ..EmbeddedReceiveBoundEntry::default()
                                            },
                                        );
                                    }
                                }
                            }
                            tracing::error!(
                                target: targets::PROTOCOL,
                                reason = %err,
                                account_block_header = ?block.header(),
                                "error while applying account-block"
                            );
                            return Err(validation_failure(vm_exec_error_to_proto(err)));
                        }
                    };

                    if is_far {
                        if let (Some(bk), Some(pk)) = (bound_key, patch_key) {
                            let (max_patch_bytes, cooldown, now) = self.embedded_receives.limits();
                            let entry = if method_failed {
                                EmbeddedReceiveBoundEntry {
                                    has_soft_mismatch: true,
                                    soft_changes_hash: block.changes_hash,
                                    soft_hash: block.hash,
                                    soft_retry_after: Some(now + cooldown),
                                    ..EmbeddedReceiveBoundEntry::default()
                                }
                            } else {
                                EmbeddedReceiveBoundEntry {
                                    has_deterministic: true,
                                    changes_hash: block.changes_hash,
                                    hash: block.hash,
                                    ..EmbeddedReceiveBoundEntry::default()
                                }
                            };
                            if let Some(changes) = tx.changes.as_ref() {
                                let dump = changes.dump();
                                if dump.len() <= max_patch_bytes {
                                    self.embedded_receives.put_patch(pk, dump.to_vec());
                                }
                            }
                            reconstructed_far_keys.push(bk);
                            self.embedded_receives.put_bound(bk, entry);
                        }
                    }
                    tx
                }
            };

            if let Err(err) = self.chain.force_add_account_block_transaction(insert, tx) {
                tracing::error!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    account_block_header = ?block.header(),
                    "error while inserting account-block in pool"
                );
                return Err(Error::from(err));
            }
        }

        let transaction = match self.supervisor.apply_momentum(detailed) {
            Ok(tx) => tx,
            Err(err) => return Err(validation_failure(vm_exec_error_to_proto(err))),
        };
        if let Err(err) = self
            .chain
            .update_cache(insert, detailed, transaction.changes.as_ref())
        {
            tracing::error!(
                target: targets::PROTOCOL,
                reason = %err,
                momentum_identifier = ?detailed.momentum.identifier(),
                "error while inserting cache"
            );
            return Err(Error::from(err));
        }
        if let Err(err) = self.chain.add_momentum_transaction(insert, transaction) {
            tracing::error!(
                target: targets::PROTOCOL,
                reason = %err,
                momentum_identifier = ?detailed.momentum.identifier(),
                "error while inserting momentum"
            );
            if err.is_canonical_state_uncertain() {
                let proto_err = Error::from(err);
                tracing::error!(
                    target: targets::PROTOCOL,
                    reason = %proto_err,
                    momentum_identifier = ?detailed.momentum.identifier(),
                    "canonical chain state uncertain after failed momentum insertion, can't continue"
                );
                (self.fatal)(
                    "canonical chain state uncertain after failed momentum insertion, can't continue",
                    &proto_err,
                );
                return Err(proto_err);
            }
            if self
                .chain
                .get_frontier_momentum_store()
                .is_some_and(|s| s.identifier() != frontier_before)
            {
                tracing::error!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    momentum_identifier = ?detailed.momentum.identifier(),
                    "momentum committed despite insert error; keeping its cache state"
                );
                return Err(Error::from(err));
            }
            if let Err(rollback_err) = self
                .chain
                .rollback_cache_to(insert, detailed.momentum.previous())
            {
                let proto_rb_err = Error::from(rollback_err);
                tracing::error!(
                    target: targets::PROTOCOL,
                    reason = %proto_rb_err,
                    cause = %err,
                    momentum_identifier = ?detailed.momentum.identifier(),
                    "cache rollback failed after failed momentum insertion, can't continue"
                );
                (self.fatal)(
                    "cache rollback failed after failed momentum insertion, can't continue",
                    &proto_rb_err,
                );
                return Err(proto_rb_err);
            }
            return Err(Error::from(err));
        }
        Ok(())
    }
}

impl TxPool for ChainBridgeImpl {
    fn add_account_blocks(&self, blocks: &[AccountBlock]) -> Result<(), Error> {
        let insert = self.chain.acquire_insert(&format!(
            "Insert blocks in chain-bridge. Len:{}",
            blocks.len()
        ));
        let frontier_height = self
            .chain
            .get_frontier_momentum_store()
            .map(|s| s.identifier().height)
            .unwrap_or(0);
        let mut policy_err: Option<Error> = None;
        for block in blocks {
            if self
                .chain
                .get_patch(block.address, block.identifier())
                .is_some()
            {
                continue;
            }
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            if is_embedded_address(block.address)
                && frontier_height > block.momentum_acknowledged.height
                && frontier_height - block.momentum_acknowledged.height >= MAX_PEER_EMBEDDED_ACK_GAP
            {
                let err = Error::msg(format!(
                    "refusing peer embedded account-block with stale momentum-acknowledged height {} (frontier {})",
                    block.momentum_acknowledged.height, frontier_height
                ));
                tracing::info!(
                    target: targets::PROTOCOL,
                    account_block_header = ?block.header(),
                    ma_height = block.momentum_acknowledged.height,
                    frontier_height = frontier_height,
                    "ignoring peer embedded account-block with stale momentum-acknowledged"
                );
                if policy_err.is_none() {
                    policy_err = Some(err);
                }
                continue;
            }
            let mut block_copy = block.clone();
            let transaction = match self.supervisor.apply_block(&mut block_copy) {
                Ok(tx) => tx,
                Err(err) => {
                    tracing::error!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        account_block_header = ?block.header(),
                        "error while applying account-block"
                    );
                    return Err(vm_exec_error_to_proto(err));
                }
            };
            if let Err(err) = self
                .chain
                .add_account_block_transaction(&insert, transaction)
            {
                tracing::error!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    account_block_header = ?block.header(),
                    "error while inserting account-block in pool"
                );
                return Err(Error::from(err));
            }
        }
        drop(insert);
        match policy_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn get_transactions(&self) -> Vec<AccountBlock> {
        self.chain.get_all_uncommitted_account_blocks()
    }
}

impl ChainManager for ChainBridgeImpl {
    fn has_block(&self, hash: Hash) -> bool {
        self.chain
            .get_frontier_momentum_store()
            .and_then(|store| store.get_momentum_by_hash(hash).ok().flatten())
            .is_some()
    }

    fn get_block_hashes_from_hash(&self, hash: Hash, amount: u64) -> Result<Vec<Hash>, Error> {
        let Some(store) = self.chain.get_frontier_momentum_store() else {
            return Ok(Vec::new());
        };
        let momentums = store.get_momentums_by_hash(hash, false, amount)?;
        Ok(momentums.into_iter().map(|m| m.hash).collect())
    }

    fn get_block(&self, hash: Hash) -> Option<Arc<DetailedMomentum>> {
        let store = self.chain.get_frontier_momentum_store()?;
        let momentum = store.get_momentum_by_hash(hash).ok().flatten()?;
        let mut prefetched = Vec::with_capacity(momentum.content.0.len());
        for header in &momentum.content.0 {
            let block = store.get_account_block(*header).ok().flatten()?;
            prefetched.push(block);
        }
        Some(Arc::new(DetailedMomentum {
            momentum,
            account_blocks: prefetched,
        }))
    }

    fn get_block_by_number(&self, num: u64) -> Result<Option<Momentum>, Error> {
        let Some(store) = self.chain.get_frontier_momentum_store() else {
            return Ok(None);
        };
        Ok(store.get_momentum_by_height(num)?)
    }

    fn current_block(&self) -> Momentum {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store missing");
        store
            .get_frontier_momentum()
            .expect("failed to read frontier momentum")
            .expect("frontier momentum missing")
    }

    fn status(&self) -> (u64, Hash, Hash) {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store missing");
        let frontier = store
            .get_frontier_momentum()
            .expect("failed to read frontier momentum")
            .expect("frontier momentum missing");
        (
            frontier.height,
            frontier.hash,
            self.chain.get_genesis_momentum().hash,
        )
    }

    fn insert_chain(&self, chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        let (idx, _moved, err) = self.insert_chain_inner(chain, false);
        (idx, err)
    }

    fn insert_chain_moved(&self, chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        self.insert_chain_inner(chain, true)
    }

    fn verify_momentum(&self, detailed: &DetailedMomentum) -> Result<(), Error> {
        self.verifier.momentum(detailed).map_err(Error::from)
    }
}

/// Reports a batch refused for its shape (`refuseBatch`): its candidates do not
/// chain, or it does not attach to the local chain, attaches too deep, or is
/// not longer than the local chain.
///
/// Recomputes each candidate's hash on this refusal path: if any candidate is
/// not the momentum its hash names, returns its index with
/// `VerifierError::MHashInvalid` (untyped, not `SideChainRejected`); otherwise
/// returns `(index, Error::new(verdict))`.
pub(crate) fn refuse_batch(
    batch: &[Arc<DetailedMomentum>],
    index: usize,
    verdict: BatchRejected,
) -> (usize, Error) {
    for (at, detailed) in batch.iter().enumerate() {
        if detailed.momentum.compute_hash() != detailed.momentum.hash {
            tracing::info!(
                target: targets::PROTOCOL,
                index = at,
                momentum_identifier = ?detailed.momentum.identifier(),
                reason = %verdict.cause,
                "batch refused for its shape carries a momentum that is not what its hash names"
            );
            return (
                at,
                Error::wrap(
                    Error::from(VerifierError::MHashInvalid),
                    format!(
                        "momentum {}, in a batch refused for its shape ({})",
                        fmt_hash_height(detailed.momentum.identifier()),
                        verdict.cause
                    ),
                ),
            );
        }
    }
    (index, Error::new(verdict))
}

/// Rejects a detailed momentum whose block list is not exactly the momentum's
/// content, in content order, with no duplicate content headers
/// (`validatePrefetchedBlocks`).
///
/// How many blocks a momentum may carry is intentionally NOT checked here;
/// `verifier::max_momentum_content` runs in `insert_momentums` against the
/// frontier store.
pub(crate) fn validate_prefetched_blocks(detailed: &DetailedMomentum) -> Result<(), Error> {
    let blocks = &detailed.account_blocks;
    let content = &detailed.momentum.content.0;
    if blocks.len() != content.len() {
        return Err(Error::msg(format!(
            "prefetched account-blocks ({}) do not match momentum content ({})",
            blocks.len(),
            content.len()
        )));
    }

    let mut seen: HashSet<HashHeight> = HashSet::with_capacity(content.len());
    for (index, header) in content.iter().enumerate() {
        let block = &blocks[index];
        if block.address != header.address || block.identifier() != header.identifier() {
            return Err(Error::msg(format!(
                "prefetched account-block at index {} ({}) does not match momentum content header {}",
                index,
                fmt_account_header(block.header()),
                fmt_account_header(*header)
            )));
        }
        if !seen.insert(header.identifier()) {
            return Err(Error::msg(format!(
                "duplicate momentum content header {}",
                fmt_account_header(*header)
            )));
        }
    }
    Ok(())
}

/// Returns deep copies of the blocks, descendants included
/// (`copyAccountBlocks`).
fn copy_account_blocks(blocks: &[AccountBlock]) -> Vec<AccountBlock> {
    blocks.iter().map(AccountBlock::copy).collect()
}

/// Lists each account whose pool state the momentum's blocks can modify
/// (`momentumAddresses`).
fn momentum_addresses(detailed: &DetailedMomentum) -> Vec<Address> {
    detailed.account_blocks.iter().map(|b| b.address).collect()
}

/// Unwraps transparent [`VmExecError`] variants (`Verifier`, `Vm`, `Chain`)
/// into their underlying foreign errors so callers using `Error::find::<T>()`
/// match Go's `errors.Is` / `errors.As` semantics directly.
fn vm_exec_error_to_proto(err: VmExecError) -> Error {
    match err {
        VmExecError::Verifier(v) => Error::from(v),
        VmExecError::Vm(v) => Error::foreign(v),
        VmExecError::Chain(c) => Error::from(c),
        other => Error::from(other),
    }
}

/// Shared implementation of `chainBridge.reject` (used directly by unit tests).
pub(crate) fn reject_with(
    rejected: &RejectedCandidates,
    detailed: &DetailedMomentum,
    cause: Error,
) -> Error {
    if !rememberable(&cause) {
        return cause;
    }
    if let Some(key) = candidate_key(detailed) {
        rejected.add(key);
    }
    Error::new(SideChainRejected {
        momentum: detailed.momentum.identifier(),
        cause,
    })
}

/// Shared implementation of `chainBridge.rejectIfValidation`.
pub(crate) fn reject_if_validation_with(
    rejected: &RejectedCandidates,
    detailed: &DetailedMomentum,
    err: Error,
) -> Error {
    if err.find::<ValidationError>().is_none() {
        return err;
    }
    reject_with(rejected, detailed, err)
}

#[cfg(test)]
mod tests;
