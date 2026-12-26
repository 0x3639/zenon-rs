//! Protocol-layer bridge between the P2P sync/gossip paths and the concrete v2 dual-ledger
//! [`Chain`], [`ConsensusVerifier`], [`Verifier`], and [`Supervisor`] (`protocol/chain_bridge.go`).
//!
//! Incorporates:
//! - Concrete `Arc<Chain>` + `PinnedStagedView` lock-free reads.
//! - `AccountPool::uncommitted_count() == 0` IBD fast-path (skips `snapshot_uncommitted` /
//!   `restore_uncommitted` when the uncommitted pool is empty).
//! - Optional Stage-2 [`PreverifiedMomentum`] consultation preserving exact Go sentinel order.
//! - C3 anti-poisoning [`ProtocolError::UncommittedBody`] (`poisons_candidate_hash() == false`)
//!   and `VmError::VmRunPanic` exclusion from BOTH `rejected_candidates` and peer quarantine.
//! - `RandomState` (SipHash-1-3, C6) on all peer-keyed caches (`RejectedCandidates` &
//!   `EmbeddedReceiveCache`).

use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::sync::Arc;

use tokio::time::{Duration, Instant};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{Chain, ChainError, Genesis, InsertGuard, RemovedMomentum};
use zenon_common::logs::targets;
use zenon_common::lru::LruMap;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{is_embedded_address, AccountHeader, Address, Hash, HashHeight};
use zenon_common::{zerror, zinfo};
use zenon_consensus::{Consensus, ConsensusVerifier};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
};
use zenon_store::{Patch, PinnedStagedView};
use zenon_vm::verifier::{self, PreverifiedMomentum, Verifier, VerifierError};
use zenon_vm::{Supervisor, VmError};

use crate::attribution::decided_by_hash;
use crate::clock::{tokio_now, FatalHandler, NowFn};
use crate::error::ProtocolError;
use crate::interfaces::{ChainManager, InsertChainResult, TxPool};
use crate::pipeline::{PrefetchPool, DEFAULT_PREFETCH_THREADS};
use crate::sidechain_rejection::{
    candidate_key, fmt_account_header, fmt_hash_height, is_uncommitted_body_error, rememberable,
    validation_failure, RejectedCandidates, REJECTED_CANDIDATE_CAP, REJECTED_CANDIDATE_TTL,
};

const EMBEDDED_RECEIVE_CACHE_SIZE: usize = 128;
const MAX_CACHED_EMBEDDED_RECEIVE_PATCH_BYTES: usize = 64 * 1024;
const FAR_EMBEDDED_RETRY_COOLDOWN: Duration = Duration::from_secs(30);

/// Bounds how far behind the frontier a peer-gossiped embedded-address block's
/// `MomentumAcknowledged` may sit in [`TxPool::add_account_blocks`]
/// (`maxPeerEmbeddedAckGap`).
pub const MAX_PEER_EMBEDDED_ACK_GAP: u64 = 360;

/// Maximum side-chain rollback depth admitted automatically by `insert_chain`.
pub const MAX_SIDE_CHAIN_ROLLBACK_DEPTH: u64 = 30;

/// How long a read waits for the view that follows a rollback, and how often it looks. A rollback
/// publishes the next view within milliseconds; one that fails half-way never does.
const OVERTAKEN_VIEW_WAIT: Duration = Duration::from_secs(5);
const OVERTAKEN_VIEW_POLL: Duration = Duration::from_millis(1);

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
    bounds: LruMap<EmbeddedReceiveBoundKey, EmbeddedReceiveBoundEntry>,
    patches: LruMap<EmbeddedReceivePatchKey, Vec<u8>>,
    max_patch_bytes: usize,
    retry_cooldown: Duration,
    now: NowFn,
}

/// Bounds repeated historical reconstruction for the same canonical predecessor
/// and embedded `ContractReceive` (`embeddedReceiveCache`).
///
/// Lock discipline: `inner` is a leaf `L6` mutex held ONLY for LRU/config lookups,
/// never across VM execution, clock callbacks, or chain insertion.
struct EmbeddedReceiveCache {
    inner: Mutex<EmbeddedReceiveCacheInner>,
}

impl EmbeddedReceiveCache {
    fn new(size: usize, now: NowFn) -> Self {
        let cap = size.max(1);
        Self {
            inner: Mutex::with_rank(
                EmbeddedReceiveCacheInner {
                    bounds: LruMap::new(cap),
                    patches: LruMap::new(cap),
                    max_patch_bytes: MAX_CACHED_EMBEDDED_RECEIVE_PATCH_BYTES,
                    retry_cooldown: FAR_EMBEDDED_RETRY_COOLDOWN,
                    now,
                },
                lock_rank::L6,
            ),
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

/// Concrete [`crate::interfaces::ChainBridge`] implementation (`protocol.chainBridge`).
#[derive(Clone)]
pub struct ChainBridgeImpl {
    chain: Arc<Chain>,
    consensus: Arc<dyn ConsensusVerifier>,
    verifier: Arc<dyn Verifier>,
    supervisor: Arc<Supervisor>,
    fatal: FatalHandler,
    rejected: Arc<RejectedCandidates>,
    embedded_receives: Arc<EmbeddedReceiveCache>,
    prefetch: Arc<std::sync::OnceLock<PrefetchPool>>,
}

/// Constructs the [`ChainBridgeImpl`] used by the protocol layer (`protocol.NewChainBridge`).
pub fn new_chain_bridge(
    chain: Arc<Chain>,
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
    chain: Arc<Chain>,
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
        prefetch: Arc::new(std::sync::OnceLock::new()),
    }
}

/// Fatal message for a momentum that enforces a spork this node does not implement.
pub(crate) const UNIMPLEMENTED_SPORK_MSG: &str =
    "the chain enforces an unimplemented spork, can't continue";

/// Batch shape verdict kind passed to [`refuse_batch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BatchVerdictKind {
    Rejected,
    Misplaced,
    Inconclusive,
}

impl ChainBridgeImpl {
    /// Returns a reference to the underlying concrete [`Chain`].
    #[inline]
    pub fn chain(&self) -> &Arc<Chain> {
        &self.chain
    }

    /// Returns a reference to the bridge's [`RejectedCandidates`] memory (for Stage 4 / tests).
    #[inline]
    pub fn rejected_candidates(&self) -> &Arc<RejectedCandidates> {
        &self.rejected
    }

    /// Overrides the bridge's embedded-receive cache patch limit, retry
    /// cooldown, and clock for deterministic tests (`ConfigureEmbeddedReceiveCacheForTest`).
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

    /// Reports whether the account pool's frontier chain already contains this exact block.
    fn pool_holds_same_bytes(&self, block: &AccountBlock) -> bool {
        if self.chain.account_pool().uncommitted_count() == 0 {
            return false;
        }
        let store = self.chain.get_frontier_account_store(block.address);
        match store.by_height(block.height) {
            Ok(Some(stored)) => stored.equal_bytes(block),
            _ => false,
        }
    }

    /// Finds the first momentum rejected before, with the flag kept with its verdict.
    fn first_remembered(&self, momentums: &[Arc<DetailedMomentum>]) -> Option<(usize, bool)> {
        for (index, detailed) in momentums.iter().enumerate() {
            let verdict = candidate_key(detailed).and_then(|key| self.rejected.verdict(key));
            if let Some(listed) = verdict {
                zinfo!(
                    target: targets::PROTOCOL,
                    momentum_identifier = ?detailed.momentum.identifier(),
                    "batch carries a momentum rejected earlier, refusing before applying it"
                );
                return Some((index, listed));
            }
        }
        None
    }

    fn reject(&self, detailed: &DetailedMomentum, cause: ProtocolError) -> ProtocolError {
        reject_with(&self.rejected, detailed, cause)
    }

    fn reject_if_validation(
        &self,
        detailed: &DetailedMomentum,
        err: ProtocolError,
    ) -> ProtocolError {
        reject_if_validation_with(&self.rejected, detailed, err)
    }

    /// Inserts a batch of Stage-2 [`PreverifiedMomentum`] items under the chain insert lock,
    /// consulting pre-verified crypto/hash/PoW flags at the exact Go sentinel sites.
    pub fn insert_preverified_chain(
        &self,
        items: &[PreverifiedMomentum],
    ) -> (usize, bool, Option<ProtocolError>) {
        if items.is_empty() {
            return (0, false, Some(ProtocolError::msg("no momentums to insert")));
        }
        let wrapped: Vec<Arc<DetailedMomentum>> =
            items.iter().map(|p| Arc::new(p.detailed.clone())).collect();
        self.insert_chain_inner(&wrapped, Some(items), true)
    }

    fn insert_chain_inner(
        &self,
        momentums: &[Arc<DetailedMomentum>],
        preverified: Option<&[PreverifiedMomentum]>,
        track_moved: bool,
    ) -> (usize, bool, Option<ProtocolError>) {
        if momentums.is_empty() {
            return (0, false, Some(ProtocolError::msg("no momentums to insert")));
        }
        for (index, detailed) in momentums.iter().enumerate() {
            if let Err(err) = validate_prefetched_blocks(detailed) {
                zerror!(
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
                zerror!(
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
                    BatchVerdictKind::Rejected,
                    ProtocolError::msg(format!(
                        "momentums to insert do not chain: {} does not extend {}",
                        fmt_hash_height(momentums[index].momentum.identifier()),
                        fmt_hash_height(momentums[index - 1].momentum.identifier()),
                    )),
                );
                return (idx, false, Some(err));
            }
        }

        let a = &momentums[0];
        let b = &momentums[momentums.len() - 1];
        zinfo!(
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
                Some(ProtocolError::msg("frontier momentum store missing")),
            );
        };
        let before = match store.identifier() {
            Ok(id) => id,
            Err(err) => {
                drop(insert);
                return (0, false, Some(ProtocolError::from(err)));
            }
        };

        let (idx, err) = self.insert_chain_locked(&insert, batch, preverified, &store);

        let moved = if track_moved {
            self.chain
                .get_frontier_momentum_store()
                .and_then(|s| s.identifier().ok())
                .is_some_and(|id| id != before)
        } else {
            false
        };
        drop(insert);
        // Past this momentum the chain follows rules this node does not have. Any branch it
        // replaced is back in place by now.
        if let Some(err) = err.as_ref().filter(|err| err.is_unimplemented_spork()) {
            (self.fatal)(UNIMPLEMENTED_SPORK_MSG, err);
        }
        (idx, moved, err)
    }

    fn insert_chain_locked(
        &self,
        insert: &InsertGuard<'_>,
        batch: &[Arc<DetailedMomentum>],
        preverified: Option<&[PreverifiedMomentum]>,
        store: &zenon_chain::momentum::MomentumStore<Arc<PinnedStagedView>>,
    ) -> (usize, Option<ProtocolError>) {
        // Remove momentums which we already have.
        let mut start = 0usize;
        while start < batch.len() {
            let our = match store.get_momentum_by_height(batch[start].momentum.height) {
                Ok(m) => m,
                Err(err) => {
                    zinfo!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        "failed to get momentum by height"
                    );
                    return (start, Some(ProtocolError::from(err)));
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

        if start == batch.len() {
            zinfo!(
                target: targets::PROTOCOL,
                "nothing to insert. All momentums already inserted"
            );
            return (0, None);
        }
        let momentums = &batch[start..];
        let pv_slice = preverified.map(|p| &p[start..]);

        // Refuse any batch carrying a candidate this node already rejected on a
        // consensus check before removing or applying anything.
        if let Some((index, listed)) = self.first_remembered(momentums) {
            return (
                index + start,
                Some(self.reject(
                    &momentums[index],
                    ProtocolError::SideChainKnownInvalid { listed },
                )),
            );
        }

        let head = &momentums[0].momentum;
        let tail = &momentums[momentums.len() - 1].momentum;
        let our_frontier = match store.get_frontier_momentum() {
            Ok(Some(m)) => m,
            Ok(None) => return (0, Some(ProtocolError::msg("frontier momentum missing"))),
            Err(err) => return (0, Some(ProtocolError::from(err))),
        };

        // Side-chain path: check if it should replace our chain and rollback for insertion.
        if head.previous() != our_frontier.identifier() {
            let target = if head.height == 0 {
                None
            } else {
                match store.get_momentum_by_height(head.height - 1) {
                    Ok(m) => m,
                    Err(err) => return (0, Some(ProtocolError::from(err))),
                }
            };
            let Some(target) = target else {
                let (idx, err) = refuse_batch(
                    batch,
                    start,
                    BatchVerdictKind::Misplaced,
                    ProtocolError::msg(format!(
                        "can't link momentums to insert. No momentum at height {} to link head {} (frontier {})",
                        head.height.wrapping_sub(1),
                        fmt_hash_height(head.identifier()),
                        fmt_hash_height(our_frontier.identifier()),
                    )),
                );
                return (idx, Some(err));
            };
            if target.identifier() != head.previous() {
                zerror!(target: targets::PROTOCOL, "can't link momentums to insert");
                let (idx, err) = refuse_batch(
                    batch,
                    start,
                    BatchVerdictKind::Misplaced,
                    ProtocolError::msg(format!(
                        "can't link momentums to insert. First momentum Prev is {} but he have {}",
                        fmt_hash_height(head.previous()),
                        fmt_hash_height(target.identifier()),
                    )),
                );
                return (idx, Some(err));
            }

            // Strict `>` 30-block reorg cap (`our_frontier.height - target.height > 30`).
            if our_frontier.height.saturating_sub(target.height) > MAX_SIDE_CHAIN_ROLLBACK_DEPTH {
                let (idx, err) = refuse_batch(
                    batch,
                    start,
                    BatchVerdictKind::Misplaced,
                    ProtocolError::msg(format!(
                        "can't rollback to {}. Too far. Frontier is {}. Wanted to be able to insert {}",
                        fmt_hash_height(target.identifier()),
                        fmt_hash_height(our_frontier.identifier()),
                        fmt_hash_height(head.identifier()),
                    )),
                );
                return (idx, Some(err));
            }

            if tail.height <= our_frontier.height {
                let (idx, err) = refuse_batch(
                    batch,
                    start,
                    BatchVerdictKind::Inconclusive,
                    ProtocolError::msg("won't insert side-chain which is not longer"),
                );
                return (idx, Some(err));
            }

            // Pre-rollback consensus checks:
            // 1. Every candidate must be internally consistent.
            for (index, detailed) in momentums.iter().enumerate() {
                let pv = pv_slice.and_then(|s| s.get(index));
                if let Err(err) =
                    verifier::momentum_static_with_preverified(Some(&detailed.momentum), pv)
                {
                    zinfo!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        momentum_identifier = ?detailed.momentum.identifier(),
                        "side-chain momentum failed static verification"
                    );
                    return (
                        index + start,
                        Some(self.reject_if_validation(
                            detailed,
                            validation_failure(ProtocolError::from(err)),
                        )),
                    );
                }
            }
            // 2. Head state-dependent checks against the store at target.
            if let Err(err) = self.verifier.momentum(&without_plasma(&momentums[0])) {
                zinfo!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    momentum_identifier = ?head.identifier(),
                    "side-chain head failed verification"
                );
                return (
                    start,
                    Some(self.reject_if_validation(
                        &momentums[0],
                        validation_failure(ProtocolError::from(err)),
                    )),
                );
            }
            // 3. Head producer check against the election at target.
            match self
                .consensus
                .verify_momentum_producer_at(target.identifier(), head)
            {
                Err(err) => {
                    zinfo!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        momentum_identifier = ?head.identifier(),
                        "side-chain head producer check failed"
                    );
                    return (
                        start,
                        Some(ProtocolError::from(verifier::internal_error(err))),
                    );
                }
                Ok(false) => {
                    zinfo!(
                        target: targets::PROTOCOL,
                        momentum_identifier = ?head.identifier(),
                        producer = %head.producer(),
                        "side-chain head not signed by the elected producer"
                    );
                    return (
                        start,
                        Some(self.reject(
                            &momentums[0],
                            ProtocolError::from(VerifierError::MProducerInvalid),
                        )),
                    );
                }
                Ok(true) => {}
            }

            let removed = match self.chain.capture_branch_above(insert, target.identifier()) {
                Ok(r) => r,
                Err(err) => {
                    return (
                        0,
                        Some(ProtocolError::msg(format!(
                            "unable to capture branch above {} for rollback. Reason:{}",
                            fmt_hash_height(target.identifier()),
                            err,
                        ))),
                    );
                }
            };
            let pending_snapshot = if self.chain.account_pool().uncommitted_count() > 0 {
                let pending = self.chain.get_all_uncommitted_account_blocks();
                let pending_addresses: Vec<Address> = pending.iter().map(|b| b.address).collect();
                Some(self.chain.snapshot_uncommitted(insert, &pending_addresses))
            } else {
                None
            };

            if let Err(err) = self.rollback_side_chain(insert, target.identifier()) {
                if err.is_canonical_state_uncertain() {
                    let proto_err = ProtocolError::from(err);
                    zerror!(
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
                    Some(ProtocolError::msg(format!(
                        "unable to rollback to {}. Reason:{}",
                        fmt_hash_height(target.identifier()),
                        err,
                    ))),
                );
            }

            let (failed, committed, err) = self.insert_momentums(insert, momentums, pv_slice);
            if let Some(err) = err {
                if committed > removed.len() {
                    zinfo!(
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
                zinfo!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    target = ?target.identifier(),
                    num_momentums = removed.len(),
                    "side-chain replacement failed, restoring original branch"
                );
                if let Err(restore_err) = self.restore_branch(insert, target.identifier(), &removed)
                {
                    zerror!(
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
                if let Some(snap) = pending_snapshot {
                    if let Err(restore_err) = self.chain.restore_uncommitted(insert, Some(snap)) {
                        zerror!(
                            target: targets::PROTOCOL,
                            reason = %restore_err,
                            cause = %err,
                            target = ?target.identifier(),
                            "error while restoring account-pool after rejected side-chain"
                        );
                    }
                }
                return (
                    failed + start,
                    Some(self.reject_if_validation(&momentums[failed], err)),
                );
            }
            return (0, None);
        }

        // Extension path.
        let (failed, _committed, err) = self.insert_momentums(insert, momentums, pv_slice);
        if let Some(err) = err {
            return (
                failed + start,
                Some(self.reject_if_validation(&momentums[failed], err)),
            );
        }
        (0, None)
    }

    /// Drops whatever replaced the branch above `target` and puts the captured
    /// momentums back, in order, with their coalesced cache state (`restoreBranch`).
    fn restore_branch(
        &self,
        insert: &InsertGuard<'_>,
        target: HashHeight,
        removed: &[RemovedMomentum],
    ) -> Result<(), ProtocolError> {
        self.rollback_side_chain(insert, target)
            .map_err(ProtocolError::from)?;
        for momentum in removed {
            let changes_for_cache = momentum.changes.clone();
            let transaction = MomentumTransaction::new(
                momentum.detailed.momentum.clone(),
                momentum.changes.clone(),
            );
            if let Err(err) = self.chain.add_momentum_transaction(insert, transaction) {
                return Err(ProtocolError::msg(format!(
                    "unable to restore momentum {}. Reason:{}",
                    fmt_hash_height(momentum.detailed.momentum.identifier()),
                    err
                )));
            }
            if let Err(err) =
                self.chain
                    .update_cache(insert, &momentum.detailed, Some(&changes_for_cache))
            {
                return Err(ProtocolError::msg(format!(
                    "unable to restore cache for {}. Reason:{}",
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
        preverified: Option<&[PreverifiedMomentum]>,
    ) -> (usize, usize, Option<ProtocolError>) {
        for (index, supplied) in momentums.iter().enumerate() {
            let pv = preverified.and_then(|s| s.get(index));
            let Some(frontier_store) = self.chain.get_frontier_momentum_store() else {
                return (
                    index,
                    index,
                    Some(ProtocolError::msg("frontier momentum store missing")),
                );
            };
            let max_content = match verifier::max_momentum_content_with_params(
                &frontier_store,
                self.supervisor.params(),
            ) {
                Ok(max) => max,
                Err(err) => return (index, index, Some(ProtocolError::from(err))),
            };
            if (supplied.account_blocks.len() as u64) > max_content {
                zinfo!(
                    target: targets::PROTOCOL,
                    num_blocks = supplied.account_blocks.len(),
                    max = max_content,
                    momentum_identifier = ?supplied.momentum.identifier(),
                    "refusing momentum with too many account-blocks"
                );
                return (
                    index,
                    index,
                    Some(validation_failure(ProtocolError::from(
                        VerifierError::MContentTooBig,
                    ))),
                );
            }

            let mut candidate = supplied.momentum.clone();
            candidate.ensure_cache();
            if let Err(err) = verifier::momentum_static_with_preverified(Some(&candidate), pv) {
                zinfo!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    momentum_identifier = ?candidate.identifier(),
                    "momentum failed static verification"
                );
                return (
                    index,
                    index,
                    Some(validation_failure(ProtocolError::from(err))),
                );
            }
            if let Err(err) = verifier::momentum_timestamp_at(
                &candidate,
                &frontier_store,
                self.supervisor.params().clock.now(),
            ) {
                return (
                    index,
                    index,
                    Some(validation_failure(ProtocolError::from(err))),
                );
            }
            match self.consensus.verify_momentum_producer(&candidate) {
                Err(err) => {
                    zinfo!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        momentum_identifier = ?candidate.identifier(),
                        "momentum producer check failed"
                    );
                    return (
                        index,
                        index,
                        Some(ProtocolError::from(verifier::internal_error(err))),
                    );
                }
                Ok(false) => {
                    zinfo!(
                        target: targets::PROTOCOL,
                        momentum_identifier = ?candidate.identifier(),
                        producer = %candidate.producer(),
                        "momentum not signed by the elected producer"
                    );
                    return (
                        index,
                        index,
                        Some(validation_failure(ProtocolError::from(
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

            // IBD fast-path: skip snapshot when uncommitted pool AND momentum blocks are both empty;
            // otherwise `snapshot_uncommitted` is zero-alloc when `managers.is_empty()`.
            let snapshot = if self.chain.account_pool().uncommitted_count() == 0
                && detailed.account_blocks.is_empty()
            {
                None
            } else {
                Some(
                    self.chain
                        .snapshot_uncommitted(insert, &momentum_addresses(&detailed)),
                )
            };
            let frontier_before = match frontier_store.identifier() {
                Ok(id) => id,
                Err(err) => return (index, index, Some(ProtocolError::from(err))),
            };

            if let Err(err) = self.insert_momentum(insert, &mut detailed, frontier_before, pv) {
                if self
                    .chain
                    .get_frontier_momentum_store()
                    .and_then(|s| s.identifier().ok())
                    .is_some_and(|id| id != frontier_before)
                {
                    zerror!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        momentum_identifier = ?detailed.momentum.identifier(),
                        "momentum committed despite insert error; not restoring account-pool"
                    );
                    return (index, index + 1, Some(err));
                }
                if let Some(snap) = snapshot {
                    if let Err(restore_err) = self.chain.restore_uncommitted(insert, Some(snap)) {
                        zerror!(
                            target: targets::PROTOCOL,
                            reason = %restore_err,
                            momentum_identifier = ?detailed.momentum.identifier(),
                            "error while restoring account-pool after failed momentum"
                        );
                    }
                }
                return (index, index, Some(err));
            }
        }
        (0, momentums.len(), None)
    }

    /// Applies the momentum's blocks to the pool, then validates and commits
    /// the momentum with its coalesced cache state (`insertMomentum`).
    fn insert_momentum(
        &self,
        insert: &InsertGuard<'_>,
        detailed: &mut DetailedMomentum,
        frontier_before: HashHeight,
        preverified: Option<&PreverifiedMomentum>,
    ) -> Result<(), ProtocolError> {
        let renewal_start = self
            .supervisor
            .params()
            .community_spork_address_renewal_start_height;
        let contract_receive_rules = detailed.momentum.height >= renewal_start;
        let mut historical_descendants: HashSet<AccountHeader, RandomState> =
            HashSet::with_hasher(RandomState::new());
        for (idx, block) in detailed.account_blocks.iter().enumerate() {
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            if block.hash.is_zero() {
                return Err(validation_failure(ProtocolError::from(
                    VerifierError::AbHashMissing,
                )));
            }
            let hash_ok = preverified
                .and_then(|pv| pv.block_flags_for(idx))
                .and_then(|f| f.hash_result())
                .unwrap_or_else(|| block.compute_hash() == block.hash);
            if !hash_ok {
                return Err(validation_failure(ProtocolError::from(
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
        for (idx, block) in detailed.account_blocks.iter().enumerate() {
            if block.block_type != BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            if block.hash.is_zero() {
                return Err(validation_failure(ProtocolError::from(
                    VerifierError::AbHashMissing,
                )));
            }
            if !contract_receive_rules && historical_descendants.contains(&block.header()) {
                continue;
            }
            let hash_ok = preverified
                .and_then(|pv| pv.block_flags_for(idx))
                .and_then(|f| f.hash_result())
                .unwrap_or_else(|| block.compute_hash() == block.hash);
            if !hash_ok {
                return Err(validation_failure(ProtocolError::from(
                    VerifierError::AbHashInvalid,
                )));
            }
        }

        let mut reconstructed_far_keys: Vec<EmbeddedReceiveBoundKey> = Vec::new();
        let res = self.insert_momentum_body(
            insert,
            detailed,
            frontier_before,
            preverified,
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
        preverified: Option<&PreverifiedMomentum>,
        reconstructed_far_keys: &mut Vec<EmbeddedReceiveBoundKey>,
    ) -> Result<(), ProtocolError> {
        let momentum_height = detailed.momentum.height;
        for (idx, block) in detailed.account_blocks.iter_mut().enumerate() {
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
                    .map(|p| p.hash())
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
                            let err = ProtocolError::wrap(
                                ProtocolError::from(VmError::AutoReceiveChangesHashMismatch),
                                format!(
                                    "expected {} but got {}",
                                    entry.changes_hash, block.changes_hash
                                ),
                            );
                            zerror!(
                                target: targets::PROTOCOL,
                                reason = %err,
                                account_block_header = ?block.header(),
                                "error while applying account-block"
                            );
                            return Err(validation_failure(err));
                        }
                        if block.hash != entry.hash {
                            let err = ProtocolError::wrap(
                                ProtocolError::from(VmError::AutoReceiveHashMismatch),
                                format!("expected {} but got {}", entry.hash, block.hash),
                            );
                            zerror!(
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
                                let cause = ProtocolError::msg(format!(
                                    "deferring repeated historical reconstruction for failed embedded receive {} until {:?}",
                                    fmt_account_header(block.header()),
                                    soft_retry_after
                                ));
                                zinfo!(
                                    target: targets::PROTOCOL,
                                    account_block_header = ?block.header(),
                                    retry_after = ?soft_retry_after,
                                    "deferring repeated historical reconstruction for failed embedded receive"
                                );
                                return Err(ProtocolError::import_deferred(
                                    soft_retry_after,
                                    Some(cause),
                                ));
                            }
                        }
                    }

                    if let Some(dump) = self.embedded_receives.get_patch(&pk) {
                        if let Err(err) = self
                            .supervisor
                            .verify_block_in_momentum(block, momentum_height)
                        {
                            zerror!(
                                target: targets::PROTOCOL,
                                reason = %err,
                                account_block_header = ?block.header(),
                                "error while applying account-block"
                            );
                            return Err(validation_failure(ProtocolError::from(err)));
                        }
                        if let Ok(patch) = Patch::from_dump(&dump) {
                            transaction = Some(AccountBlockTransaction {
                                block: block.clone(),
                                changes: Some(patch),
                            });
                        }
                    } else if let Some(retry_after) = entry.retry_after {
                        if now < retry_after {
                            let cause = ProtocolError::msg(format!(
                                "deferring repeated historical reconstruction for embedded receive {} until {:?}",
                                fmt_account_header(block.header()),
                                retry_after
                            ));
                            zinfo!(
                                target: targets::PROTOCOL,
                                account_block_header = ?block.header(),
                                retry_after = ?retry_after,
                                "deferring repeated historical reconstruction for embedded receive"
                            );
                            return Err(ProtocolError::import_deferred(retry_after, Some(cause)));
                        }
                    }
                }
            }

            let tx = match transaction {
                Some(tx) => tx,
                None => {
                    let block_flags = preverified.and_then(|pv| pv.block_flags_for(idx));
                    let (tx, method_failed) = match self
                        .supervisor
                        .apply_block_in_momentum_status_with_preverified(
                            block,
                            momentum_height,
                            block_flags,
                        ) {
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
                            zerror!(
                                target: targets::PROTOCOL,
                                reason = %err,
                                account_block_header = ?block.header(),
                                "error while applying account-block"
                            );
                            return Err(validation_failure(ProtocolError::from(err)));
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
                                    self.embedded_receives.put_patch(pk, dump);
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
                zerror!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    account_block_header = ?block.header(),
                    "error while inserting account-block in pool"
                );
                return Err(ProtocolError::from(err));
            }
        }

        // The momentum is checked with the blocks as executed: plasma a peer wrote into them
        // counts for nothing.
        let transaction = match preverified {
            Some(pv) => {
                let executed = PreverifiedMomentum {
                    detailed: std::mem::take(detailed),
                    block_flags: Vec::new(),
                    ..*pv
                };
                let transaction = self.supervisor.apply_momentum_with_preverified(&executed);
                *detailed = executed.detailed;
                transaction
            }
            None => self.supervisor.apply_momentum(detailed),
        };
        let transaction = match transaction {
            Ok(tx) => tx,
            Err(err) => {
                let err = validation_failure(ProtocolError::from(err));
                if err.is_validation_tagged() && is_uncommitted_body_error(detailed, &err) {
                    let id = detailed.momentum.identifier();
                    return Err(ProtocolError::uncommitted_body(id, err));
                }
                return Err(err);
            }
        };
        let changes_for_cache = transaction.changes.clone();

        if let Err(err) = self.chain.add_momentum_transaction(insert, transaction) {
            zerror!(
                target: targets::PROTOCOL,
                reason = %err,
                momentum_identifier = ?detailed.momentum.identifier(),
                "error while inserting momentum"
            );
            if err.is_canonical_state_uncertain() {
                let proto_err = ProtocolError::from(err);
                zerror!(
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
            return Err(ProtocolError::from(err));
        }

        if let Err(err) = self
            .chain
            .update_cache(insert, detailed, changes_for_cache.as_ref())
        {
            zerror!(
                target: targets::PROTOCOL,
                reason = %err,
                momentum_identifier = ?detailed.momentum.identifier(),
                "error while verifying coalesced cache"
            );
            return Err(ProtocolError::from(err));
        }
        Ok(())
    }
}

impl TxPool for ChainBridgeImpl {
    fn add_account_blocks(&self, blocks: &[AccountBlock]) -> Result<(), ProtocolError> {
        let insert = self.chain.acquire_insert(&format!(
            "Insert blocks in chain-bridge. Len:{}",
            blocks.len()
        ));
        let frontier_height = self
            .chain
            .get_frontier_momentum_store()
            .and_then(|s| s.identifier().ok())
            .map(|id| id.height)
            .unwrap_or(0);
        // One gossip message carries blocks of unrelated accounts, so a block that
        // fails says nothing about the ones behind it.
        let mut first_err: Option<ProtocolError> = None;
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
                let err = ProtocolError::msg(format!(
                    "refusing peer embedded account-block with stale momentum-acknowledged height {} (frontier {})",
                    block.momentum_acknowledged.height, frontier_height
                ));
                zinfo!(
                    target: targets::PROTOCOL,
                    account_block_header = ?block.header(),
                    ma_height = block.momentum_acknowledged.height,
                    frontier_height = frontier_height,
                    "ignoring peer embedded account-block with stale momentum-acknowledged"
                );
                first_err.get_or_insert(err);
                continue;
            }
            let mut block_copy = block.clone();
            let transaction = match self.supervisor.apply_block(&mut block_copy) {
                Ok(tx) => tx,
                Err(err) => {
                    zerror!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        account_block_header = ?block.header(),
                        "error while applying account-block"
                    );
                    first_err.get_or_insert(ProtocolError::from(err));
                    continue;
                }
            };
            if let Err(err) = self
                .chain
                .add_account_block_transaction(&insert, transaction)
            {
                zerror!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    account_block_header = ?block.header(),
                    "error while inserting account-block in pool"
                );
                first_err.get_or_insert(ProtocolError::from(err));
            }
        }
        drop(insert);
        first_err.map_or(Ok(()), Err)
    }

    fn get_transactions(&self) -> Vec<AccountBlock> {
        self.chain.get_all_uncommitted_account_blocks()
    }
}

impl ChainBridgeImpl {
    /// Runs `read` on the frontier store, or returns `None` when the chain is closed.
    ///
    /// go-zenon-v1 reads database snapshots, which a rollback leaves alone. A view here refuses
    /// reads once a rollback has overtaken it, until the next one is published a few file syncs
    /// later. Callers must not take that for a missing momentum or a broken store, so the read is
    /// repeated on the next view.
    fn read_chain<T>(
        &self,
        read: impl Fn(&MomentumStore<Arc<PinnedStagedView>>) -> Result<T, ChainError>,
    ) -> Option<Result<T, ChainError>> {
        let deadline = std::time::Instant::now() + OVERTAKEN_VIEW_WAIT;
        loop {
            let store = self.chain.get_frontier_momentum_store()?;
            let result = read(&store);
            let view = store.kv().base_view();
            let overtaken = view.height_log().reorg_epoch() != view.reorg_epoch();
            if result.is_ok() || !overtaken || std::time::Instant::now() >= deadline {
                return Some(result);
            }
            std::thread::sleep(OVERTAKEN_VIEW_POLL);
        }
    }
}

impl ChainManager for ChainBridgeImpl {
    fn has_block(&self, hash: Hash) -> bool {
        self.read_chain(|store| store.get_momentum_by_hash(hash))
            .and_then(|read| read.ok().flatten())
            .is_some()
    }

    fn get_block_hashes_from_hash(
        &self,
        hash: Hash,
        amount: u64,
    ) -> Result<Vec<Hash>, ProtocolError> {
        let Some(momentums) =
            self.read_chain(|store| store.get_momentums_by_hash(hash, false, amount))
        else {
            return Ok(Vec::new());
        };
        Ok(momentums?.into_iter().map(|m| m.hash).collect())
    }

    fn get_block(&self, hash: Hash) -> Option<Arc<DetailedMomentum>> {
        let detailed = self.read_chain(|store| {
            let Some(momentum) = store.get_momentum_by_hash(hash)? else {
                return Ok(None);
            };
            let mut prefetched = Vec::with_capacity(momentum.content.0.len());
            for header in &momentum.content.0 {
                let Some(block) = store.get_account_block(*header)? else {
                    return Ok(None);
                };
                prefetched.push(block);
            }
            Ok(Some(DetailedMomentum {
                momentum,
                account_blocks: prefetched,
            }))
        })?;
        detailed.ok().flatten().map(Arc::new)
    }

    fn get_block_by_number(&self, num: u64) -> Result<Option<Momentum>, ProtocolError> {
        match self.read_chain(|store| store.get_momentum_by_height(num)) {
            Some(read) => Ok(read?),
            None => Ok(None),
        }
    }

    fn current_block(&self) -> Momentum {
        self.read_chain(MomentumStore::get_frontier_momentum)
            .expect("frontier momentum store missing")
            .expect("failed to read frontier momentum")
            .expect("frontier momentum missing")
    }

    fn status(&self) -> (u64, Hash, Hash) {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .expect("frontier momentum store missing");
        // The view carries its frontier, so a rollback cannot get in the way.
        let frontier = store.kv().frontier();
        (
            frontier.height,
            frontier.hash,
            self.chain.get_genesis_momentum().hash,
        )
    }

    fn insert_chain(&self, chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        let (idx, _moved, err) = self.insert_chain_inner(chain, None, false);
        (idx, err)
    }

    fn insert_chain_moved(
        &self,
        chain: &[Arc<DetailedMomentum>],
    ) -> (usize, bool, Option<ProtocolError>) {
        self.insert_chain_inner(chain, None, true)
    }

    fn insert_preverified_chain(
        &self,
        items: &[PreverifiedMomentum],
    ) -> (usize, bool, Option<ProtocolError>) {
        ChainBridgeImpl::insert_preverified_chain(self, items)
    }

    fn prefetch_hint(&self, detailed: &DetailedMomentum) {
        let pool = self.prefetch.get_or_init(|| {
            PrefetchPool::spawn(
                DEFAULT_PREFETCH_THREADS,
                self.chain.shared_frontier_view(),
                self.chain.hot_cache(),
                512,
            )
        });
        pool.hint_momentum(detailed);
    }

    fn drain_storage(&self) -> Result<(), ProtocolError> {
        self.chain.drain_storage().map_err(ProtocolError::from)
    }
}

/// Reports a batch refused for its shape (`refuseBatch`).
pub(crate) fn refuse_batch(
    batch: &[Arc<DetailedMomentum>],
    index: usize,
    verdict: BatchVerdictKind,
    cause: ProtocolError,
) -> (usize, ProtocolError) {
    for (at, detailed) in batch.iter().enumerate() {
        if detailed.momentum.compute_hash() != detailed.momentum.hash {
            zinfo!(
                target: targets::PROTOCOL,
                index = at,
                momentum_identifier = ?detailed.momentum.identifier(),
                reason = %cause,
                "batch refused for its shape carries a momentum that is not what its hash names"
            );
            return (
                at,
                ProtocolError::wrap(
                    ProtocolError::from(VerifierError::MHashInvalid),
                    format!(
                        "momentum {}, in a batch refused for its shape ({cause})",
                        fmt_hash_height(detailed.momentum.identifier()),
                    ),
                ),
            );
        }
    }
    let wrapped = match verdict {
        BatchVerdictKind::Rejected => ProtocolError::BatchRejected {
            cause: Box::new(cause),
        },
        BatchVerdictKind::Misplaced => ProtocolError::BatchMisplaced {
            cause: Box::new(cause),
        },
        BatchVerdictKind::Inconclusive => ProtocolError::BatchInconclusive {
            cause: Box::new(cause),
        },
    };
    (index, wrapped)
}

/// Rejects a detailed momentum whose block list is not exactly the momentum's
/// content, in content order, with no duplicate content headers (`validatePrefetchedBlocks`).
///
/// Wraps failures as non-poisoning [`ProtocolError::UncommittedBody`] per §6.1.
pub(crate) fn validate_prefetched_blocks(detailed: &DetailedMomentum) -> Result<(), ProtocolError> {
    let blocks = &detailed.account_blocks;
    let content = &detailed.momentum.content.0;
    let mom_id = detailed.momentum.identifier();
    if blocks.len() != content.len() {
        return Err(ProtocolError::uncommitted_body(
            mom_id,
            ProtocolError::msg(format!(
                "prefetched account-blocks ({}) do not match momentum content ({})",
                blocks.len(),
                content.len()
            )),
        ));
    }

    let mut seen: HashSet<HashHeight, RandomState> =
        HashSet::with_capacity_and_hasher(content.len(), RandomState::new());
    for (index, header) in content.iter().enumerate() {
        let block = &blocks[index];
        if block.address != header.address || block.identifier() != header.identifier() {
            return Err(ProtocolError::uncommitted_body(
                mom_id,
                ProtocolError::msg(format!(
                    "prefetched account-block at index {} ({}) does not match momentum content header {}",
                    index,
                    fmt_account_header(block.header()),
                    fmt_account_header(*header)
                )),
            ));
        }
        if !seen.insert(header.identifier()) {
            return Err(ProtocolError::uncommitted_body(
                mom_id,
                ProtocolError::msg(format!(
                    "duplicate momentum content header {}",
                    fmt_account_header(*header)
                )),
            ));
        }
    }
    Ok(())
}

fn copy_account_blocks(blocks: &[AccountBlock]) -> Vec<AccountBlock> {
    blocks.iter().map(AccountBlock::copy).collect()
}

/// `detailed` without the plasma fields, which no hash covers and execution fills in. What a
/// peer wrote there must not count towards the size of the content.
fn without_plasma(detailed: &DetailedMomentum) -> DetailedMomentum {
    let mut detailed = detailed.clone();
    for block in &mut detailed.account_blocks {
        block.base_plasma = 0;
        block.total_plasma = 0;
    }
    detailed
}

fn momentum_addresses(detailed: &DetailedMomentum) -> Vec<Address> {
    detailed.account_blocks.iter().map(|b| b.address).collect()
}

/// Shared implementation of `chainBridge.reject` with C3 anti-poisoning disposition.
///
/// - If `is_uncommitted_body_error(detailed, &cause)` -> returns non-poisoning
///   [`ProtocolError::UncommittedBody`] (`poisons_candidate_hash() == false`,
///   `quarantines_peer() == true`) WITHOUT inserting into `rejected`.
/// - If `!rememberable(&cause)` (context verdict or `VmRunPanic`) -> returns `cause` unchanged.
/// - Otherwise -> inserts `candidate_key(detailed)` into `rejected` and returns
///   [`ProtocolError::SideChainRejected`].
pub(crate) fn reject_with(
    rejected: &RejectedCandidates,
    detailed: &DetailedMomentum,
    cause: ProtocolError,
) -> ProtocolError {
    if cause.is_vm_run_panic() {
        return cause;
    }
    if is_uncommitted_body_error(detailed, &cause) {
        return ProtocolError::uncommitted_body(detailed.momentum.identifier(), cause);
    }
    if !rememberable(&cause) {
        return cause;
    }
    if let Some(key) = candidate_key(detailed) {
        rejected.add_verdict(key, decided_by_hash(detailed, &cause));
    }
    ProtocolError::side_chain_rejected(detailed.momentum.identifier(), cause)
}

/// Shared implementation of `chainBridge.rejectIfValidation`.
pub(crate) fn reject_if_validation_with(
    rejected: &RejectedCandidates,
    detailed: &DetailedMomentum,
    err: ProtocolError,
) -> ProtocolError {
    if err.is_uncommitted_body() {
        return err;
    }
    if !err.is_validation_tagged() {
        return err;
    }
    reject_with(rejected, detailed, err)
}

#[cfg(test)]
mod tests;
