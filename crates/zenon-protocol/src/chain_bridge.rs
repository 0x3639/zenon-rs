//! Protocol-layer bridge between the P2P sync/gossip paths and the concrete v2 dual-ledger
//! [`Chain`], [`ConsensusVerifier`], [`Verifier`], and [`Supervisor`] (`protocol/chain_bridge.go`).
//!
//! Incorporates:
//! - Concrete `Arc<Chain>` + `PinnedStagedView` lock-free reads.
//! - A [`MomentumOverlay`] per imported momentum, so the account pool only learns of it once it is
//!   committed.
//! - Optional Stage-2 [`PreverifiedMomentum`] consultation preserving exact Go sentinel order.
//! - C3 anti-poisoning [`ProtocolError::UncommittedBody`] (`poisons_candidate_hash() == false`)
//!   and `VmError::VmRunPanic` exclusion from `rejected_candidates`.
//! - `RandomState` (SipHash-1-3, C6) on all peer-keyed caches (`RejectedCandidates` &
//!   `EmbeddedReceiveCache`).

use std::collections::hash_map::RandomState;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant as StdInstant;

use tokio::sync::Notify;
use tokio::time::{Duration, Instant};
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{
    AccountStates, AdmissionAttempt, AdmissionWaitPolicy, Chain, ChainError, Genesis, InsertGuard,
    MomentumOverlay, PriceGrace, RemovedMomentum, MAX_ADMISSION_REORG_WAIT,
};
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::{targets, Level};
use zenon_common::lru::LruMap;
use zenon_common::storage::KvRead;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{is_embedded_address, AccountHeader, Address, Hash, HashHeight};
use zenon_common::{zdebug, zerror, zinfo, zlog};
use zenon_consensus::{Consensus, ConsensusError, ConsensusVerifier};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_store::{height_by_hash_key, Patch, PinnedStagedView};
use zenon_vm::verifier::{self, PreverifiedMomentum, Verifier, VerifierError};
use zenon_vm::{Supervisor, VmError};

use crate::attribution::decided_by_hash;
use crate::blocks_reply::read_served_momentum;
use crate::clock::{tokio_now, FatalHandler, NowFn};
use crate::downloader::MAX_HASH_FETCH;
use crate::error::ProtocolError;
use crate::interfaces::{imported_one, ChainManager, GossipAdmission, InsertChainResult, TxPool};
use crate::pipeline::{PrefetchPool, DEFAULT_PREFETCH_THREADS};
use crate::rebroadcast::{DueBlocks, Rebroadcaster};
use crate::sidechain_rejection::{
    account_block_failure, fmt_account_header, fmt_hash_height, is_uncommitted_body_error,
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

/// How far ahead of the local clock a relayed momentum may be for its producer to be looked up
/// (`RelayedMaxAhead`), in seconds. The schedule of a later slot may not be settled yet, and each
/// lookup of one is stored.
const RELAYED_MAX_AHEAD_SECS: u64 = 60;

const _: () = assert!(MAX_SIDE_CHAIN_ROLLBACK_DEPTH <= zenon_chain::cache::CACHE_REORG_DEPTH);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EmbeddedReceiveBoundKey {
    frontier: HashHeight,
    address: Address,
    previous: HashHeight,
    ack: HashHeight,
    from_block_hash: Hash,
    momentum_height: u64,
}

impl EmbeddedReceiveBoundKey {
    /// The key of `block` in the momentum at `momentum_height` that extends `frontier`.
    fn new(
        frontier: HashHeight,
        momentum_height: u64,
        block: &AccountBlock,
    ) -> Result<Self, VerifierError> {
        Ok(Self {
            frontier,
            address: block.address,
            previous: verifier::link_previous(block)?,
            ack: block.momentum_acknowledged,
            from_block_hash: block.from_block_hash,
            momentum_height,
        })
    }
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

impl EmbeddedReceiveBoundEntry {
    /// Until when `block` must wait, if executing it again is still cooling down. `cached` tells
    /// whether its patch is at hand, which spares the execution.
    fn wait_until(
        &self,
        block: &AccountBlock,
        now: Instant,
        cached: impl FnOnce() -> bool,
    ) -> Option<Instant> {
        if !self.has_deterministic
            && self.has_soft_mismatch
            && (block.changes_hash != self.soft_changes_hash || block.hash != self.soft_hash)
        {
            if let Some(until) = self.soft_retry_after.filter(|until| now < *until) {
                return Some(until);
            }
        }
        self.retry_after.filter(|until| now < *until && !cached())
    }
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

    /// Whether the patch of `block` is kept, whatever the patch before it was.
    fn has_patch(&self, bound: &EmbeddedReceiveBoundKey, block: &AccountBlock) -> bool {
        self.inner.lock().patches.iter().any(|(key, _)| {
            key.bound == *bound && key.changes_hash == block.changes_hash && key.hash == block.hash
        })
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
    pub(crate) rebroadcaster: Arc<Rebroadcaster>,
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
        rebroadcaster: Arc::new(Rebroadcaster::new(Arc::clone(&chain))),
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
            let err = ChainError::CanonicalStateUncertain {
                cause: Box::new(ChainError::Other(format!(
                    "canonical chain rolled back to {} but cache rollback failed",
                    fmt_hash_height(identifier)
                ))),
                rollback_err: Box::new(err),
            };
            return Err(self.chain.halt(insert, &err));
        }
        Ok(())
    }

    /// The first momentum whose hash was refused before, and what to say about it.
    fn first_remembered(
        &self,
        momentums: &[Arc<DetailedMomentum>],
    ) -> Option<(usize, ProtocolError)> {
        let index = momentums
            .iter()
            .position(|detailed| self.rejected.has(detailed.momentum.hash))?;
        let identifier = momentums[index].momentum.identifier();
        zdebug!(
            target: targets::PROTOCOL,
            momentum_identifier = ?identifier,
            "batch carries a momentum rejected earlier, refusing before applying it"
        );
        // Not remembered anew: the hour begins with the verdict.
        let cause = ProtocolError::SideChainKnownInvalid;
        Some((index, ProtocolError::side_chain_rejected(identifier, cause)))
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
        self.insert_chain_inner(&wrapped, Some(items), true, false)
    }

    /// [`ChainManager::insert_relayed`]. Unless the momentum extends the frontier, all of it is
    /// left to the import, which finds out what it is under the insert lock.
    fn insert_relayed_momentum(
        &self,
        detailed: &Arc<DetailedMomentum>,
        preverify: &dyn Fn() -> Vec<PreverifiedMomentum>,
    ) -> Result<(), ProtocolError> {
        let batch = std::slice::from_ref(detailed);
        self.chain.check_not_halted()?;
        if let Some((_, refused)) = self.first_remembered(batch) {
            return Err(refused);
        }
        let checked = match self.check_relayed(&self.frontier_store()?, detailed) {
            // The parent may be gone, which leaves nothing to look the producer up by.
            Err(err) if !err.quarantines_peer() && !self.extends_frontier(detailed)? => false,
            checked => checked?,
        };
        let preverified = checked.then(preverify);
        imported_one(self.insert_chain_inner(batch, preverified.as_deref(), true, !checked))
    }

    fn extends_frontier(&self, detailed: &DetailedMomentum) -> Result<bool, ProtocolError> {
        let frontier = self.frontier_store()?.get_frontier_identifier()?;
        Ok(detailed.momentum.previous() == frontier)
    }

    /// Checks a momentum that a peer merely relayed, if it extends the frontier of `store`, and
    /// reports whether it does (`checkRelayed`).
    ///
    /// Nobody answers for a relayed momentum, so this comes before its account-blocks are verified
    /// or executed: otherwise anyone could have this node do that for worthless momentums for free.
    fn check_relayed(
        &self,
        store: &MomentumStore<impl KvRead>,
        detailed: &DetailedMomentum,
    ) -> Result<bool, ProtocolError> {
        let momentum = &detailed.momentum;
        if momentum.previous() != store.get_frontier_identifier()? {
            return Ok(false);
        }
        let now = self.chain.params().clock.now_unix() as u64;
        let checked = if momentum.timestamp_unix > now.saturating_add(RELAYED_MAX_AHEAD_SECS) {
            Err(verdict(VerifierError::MTimestampInTheFuture))
        } else {
            self.verify_signed(store, detailed)
        };
        match checked {
            Ok(()) => Ok(true),
            Err(err) => Err(self.reject_if_validation(detailed, err)),
        }
    }

    /// Checks that `detailed`, which extends a momentum of `store`, is what the producer elected
    /// for its slot signed (`verifySigned`): the header, with the fields its hash leaves out, and
    /// that the account-blocks are the ones it lists. What is in them is not looked at: that is
    /// most of the work of an import. An error that is no verdict is a failure of this node.
    fn verify_signed(
        &self,
        store: &MomentumStore<impl KvRead>,
        detailed: &DetailedMomentum,
    ) -> Result<(), ProtocolError> {
        let momentum = &detailed.momentum;
        verifier::momentum_static_with_preverified(Some(momentum), None).map_err(verdict)?;
        let priced = momentum.next_fusion_price != 0 || momentum.next_work_price != 0;
        if momentum.version < DYNAMIC_PLASMA_MOMENTUM_VERSION && priced {
            let err = verifier::uncommitted_body_error(VerifierError::MDataMustBeZero);
            return Err(verdict(err));
        }
        verifier::blocks_match_content(&momentum.content, &detailed.account_blocks)
            .map_err(verdict)?;
        let previous = store
            .get_momentum_header_by_height(momentum.previous().height)?
            .filter(|previous| previous.hash == momentum.previous_hash)
            .ok_or_else(|| {
                ProtocolError::batch_misplaced(ProtocolError::msg(format!(
                    "no momentum {} for {} to extend",
                    fmt_hash_height(momentum.previous()),
                    fmt_hash_height(momentum.identifier()),
                )))
            })?;
        if momentum.timestamp_unix <= previous.timestamp_unix {
            return Err(verdict(VerifierError::MTimestampNotIncreasing));
        }
        signed_by_elected(
            self.consensus
                .verify_momentum_producer_at(momentum.previous(), momentum),
        )
    }

    /// Turns `err` into [`ProtocolError::MomentumEarly`] if it is the verdict that `detailed`,
    /// which extends a momentum of `store`, is too far in the future, and nothing else is wrong
    /// with who made it (`markEarly`).
    ///
    /// The verifier looks at the timestamp before anything that proves who made the momentum, so
    /// that is checked here: a forgery is one on any clock, and `err` is returned as it is.
    /// Account-blocks with altered contents are found once the momentum is imported.
    fn mark_early(
        &self,
        store: &MomentumStore<impl KvRead>,
        detailed: &DetailedMomentum,
        err: ProtocolError,
    ) -> ProtocolError {
        if !matches!(
            err.verifier_error(),
            Some(VerifierError::MTimestampInTheFuture)
        ) {
            return err;
        }
        match self.verify_signed(store, detailed) {
            Ok(()) => ProtocolError::MomentumEarly,
            Err(forged) if forged.is_validation_tagged() => err,
            Err(failed) => failed,
        }
    }

    /// `unchecked`: the momentums were relayed, and [`Self::check_relayed`] did not check them.
    fn insert_chain_inner(
        &self,
        momentums: &[Arc<DetailedMomentum>],
        preverified: Option<&[PreverifiedMomentum]>,
        track_moved: bool,
        unchecked: bool,
    ) -> (usize, bool, Option<ProtocolError>) {
        if momentums.is_empty() {
            return (0, false, Some(ProtocolError::msg("no momentums to insert")));
        }

        // Every candidate must have a height and extend the one before it.
        let batch = momentums;
        for index in 0..momentums.len() {
            if momentums[index].momentum.height == 0 {
                let err = ProtocolError::batch_rejected(ProtocolError::msg(format!(
                    "momentums to insert do not chain: height 0 at index {index}"
                )));
                return (index, false, Some(err));
            }
            if index > 0
                && momentums[index].momentum.previous()
                    != momentums[index - 1].momentum.identifier()
            {
                zdebug!(
                    target: targets::PROTOCOL,
                    index = index,
                    momentum_identifier = ?momentums[index].momentum.identifier(),
                    previous = ?momentums[index].momentum.previous(),
                    preceding = ?momentums[index - 1].momentum.identifier(),
                    "momentums to insert do not chain"
                );
                let err = ProtocolError::batch_rejected(ProtocolError::msg(format!(
                    "momentums to insert do not chain: {} does not extend {}",
                    fmt_hash_height(momentums[index].momentum.identifier()),
                    fmt_hash_height(momentums[index - 1].momentum.identifier()),
                )));
                return (index, false, Some(err));
            }
        }

        let a = &momentums[0];
        let b = &momentums[momentums.len() - 1];
        zdebug!(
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

        let (idx, err) = self.insert_chain_locked(&insert, batch, preverified, &store, unchecked);

        let moved = if track_moved {
            self.chain
                .get_frontier_momentum_store()
                .and_then(|s| s.identifier().ok())
                .is_some_and(|id| id != before)
        } else {
            false
        };
        drop(insert);
        // Whatever fails on a chain that is halted, also meanwhile, fails for that. The momentums
        // are not to blame, and the chain has told the node.
        let err = match (err, self.chain.check_not_halted()) {
            (Some(err), Err(halted)) if !err.is_unimplemented_spork() => Some(halted.into()),
            (err, _) => err,
        };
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
        unchecked: bool,
    ) -> (usize, Option<ProtocolError>) {
        // Nothing is judged by a chain in an unknown state: what looks invalid there may not be.
        if let Err(err) = self.chain.check_not_halted() {
            return (0, Some(err.into()));
        }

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
        if let Some((index, refused)) = self.first_remembered(momentums) {
            return (index + start, Some(refused));
        }

        let head = &momentums[0].momentum;
        let tail = &momentums[momentums.len() - 1].momentum;
        let our_frontier = match store.get_frontier_identifier() {
            Ok(frontier) if frontier.height == 0 => {
                return (0, Some(ProtocolError::msg("frontier momentum missing")));
            }
            Ok(frontier) => frontier,
            Err(err) => return (0, Some(ProtocolError::from(err))),
        };

        // Side-chain path: check if it should replace our chain and rollback for insertion.
        if head.previous() != our_frontier {
            let target = match store.get_momentum_by_height(head.height - 1) {
                Ok(m) => m,
                Err(err) => return (0, Some(ProtocolError::from(err))),
            };
            let Some(target) = target else {
                let err = ProtocolError::batch_misplaced(ProtocolError::msg(format!(
                        "can't link momentums to insert. No momentum at height {} to link head {} (frontier {})",
                        head.height - 1,
                        fmt_hash_height(head.identifier()),
                        fmt_hash_height(our_frontier),
                    )));
                return (start, Some(err));
            };
            if target.identifier() != head.previous() {
                zdebug!(target: targets::PROTOCOL, "can't link momentums to insert");
                let err = ProtocolError::batch_misplaced(ProtocolError::msg(format!(
                    "can't link momentums to insert. First momentum Prev is {} but he have {}",
                    fmt_hash_height(head.previous()),
                    fmt_hash_height(target.identifier()),
                )));
                return (start, Some(err));
            }

            // Strict `>` 30-block reorg cap (`our_frontier.height - target.height > 30`).
            if our_frontier.height.saturating_sub(target.height) > MAX_SIDE_CHAIN_ROLLBACK_DEPTH {
                let err = ProtocolError::batch_misplaced(ProtocolError::msg(format!(
                    "can't rollback to {}. Too far. Frontier is {}. Wanted to be able to insert {}",
                    fmt_hash_height(target.identifier()),
                    fmt_hash_height(our_frontier),
                    fmt_hash_height(head.identifier()),
                )));
                return (start, Some(err));
            }

            if tail.height <= our_frontier.height {
                let err = ProtocolError::batch_inconclusive(ProtocolError::msg(
                    "won't insert side-chain which is not longer",
                ));
                return (start, Some(err));
            }

            // A branch that has to wait costs neither a signature check nor a rollback.
            if let Some((index, err)) = self.first_cooling_down(momentums) {
                return (index + start, Some(err));
            }

            // Pre-rollback consensus checks:
            // 1. Every candidate must be internally consistent, up to the first one the branch
            //    replaces ours without. Past that a failure only ends the import.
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
                    if index > 0 && momentums[index - 1].momentum.height > our_frontier.height {
                        break;
                    }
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
            if let Err(err) = self.verifier.momentum(&momentums[0]) {
                let err = self.mark_early(store, &momentums[0], verdict(err));
                zinfo!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    momentum_identifier = ?head.identifier(),
                    "side-chain head failed verification"
                );
                return (start, Some(self.reject_if_validation(&momentums[0], err)));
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

            if let Err(err) = self.rollback_side_chain(insert, target.identifier()) {
                if err.is_canonical_state_uncertain() {
                    zerror!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        target = ?target.identifier(),
                        "chain state uncertain after failed side-chain rollback, can't continue"
                    );
                    return (0, Some(err.into()));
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
                // Putting the old branch back would write on top of a state nobody knows.
                if self.chain.check_not_halted().is_err() {
                    return (failed + start, Some(err));
                }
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
                    // Both errors, as `ReorgManager` joins them here.
                    let cause = ChainError::Other(format!("{restore_err}\n{err}"));
                    let err = ProtocolError::from(self.chain.halt(insert, &cause));
                    zerror!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        target = ?target.identifier(),
                        "chain state uncertain after failed side-chain restore, can't continue"
                    );
                    return (failed + start, Some(err));
                }
                return (
                    failed + start,
                    Some(self.reject_if_validation(&momentums[failed], err)),
                );
            }
            return (0, None);
        }

        // Extension path.
        if unchecked {
            // The frontier moved to its parent just now.
            if let Err(err) = self.check_relayed(store, &momentums[0]) {
                return (start, Some(err));
            }
        }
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
            let mut candidate = supplied.momentum.clone();
            candidate.ensure_cache();
            if let Err(err) = self.check_before_execution(supplied, &candidate, pv) {
                let err = self.mark_early(&frontier_store, supplied, err);
                zinfo!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    momentum_identifier = ?candidate.identifier(),
                    "momentum refused before execution"
                );
                return (index, index, Some(err));
            }

            let mut detailed = DetailedMomentum {
                momentum: candidate,
                account_blocks: copy_account_blocks(&supplied.account_blocks),
            };

            let frontier_before = match frontier_store.identifier() {
                Ok(id) => id,
                Err(err) => return (index, index, Some(ProtocolError::from(err))),
            };

            // A momentum is committed if it could be added. The frontier may not tell any more: the
            // store closes when the node stops.
            let changes = match self.insert_momentum(insert, &mut detailed, frontier_before, pv) {
                Ok(changes) => changes,
                Err(err) => return (index, index, Some(err)),
            };
            if let Err(err) = self.chain.update_cache(insert, &detailed, changes.as_ref()) {
                zerror!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    momentum_identifier = ?detailed.momentum.identifier(),
                    "momentum committed despite insert error"
                );
                return (index, index + 1, Some(ProtocolError::from(err)));
            }
        }
        (0, momentums.len(), None)
    }

    /// Checks the next momentum before any of its account-blocks is executed, so one refused here
    /// costs no execution and leaves no trace in the embedded-receive cache.
    ///
    /// go-zenon-v1 looks at the hash, signature and producer last, after the changes hash. The VM
    /// does so too and decides on an empty momentum: a wrong changes hash of one is remembered and
    /// held against the peer that listed it, whatever else is wrong.
    fn check_before_execution(
        &self,
        supplied: &DetailedMomentum,
        candidate: &Momentum,
        preverified: Option<&PreverifiedMomentum>,
    ) -> Result<(), ProtocolError> {
        self.supervisor
            .verify_momentum(supplied)
            .map_err(|err| validation_failure(ProtocolError::from(err)))?;
        if candidate.content.0.is_empty() {
            return Ok(());
        }
        verify_account_block_commitments(
            &supplied.account_blocks,
            self.supervisor
                .params()
                .are_contract_receive_rules_enforced(candidate.height),
            preverified,
        )
        .map_err(|err| ProtocolError::uncommitted_body(candidate.identifier(), verdict(err)))?;
        verifier::momentum_static_with_preverified(Some(candidate), preverified)
            .map_err(verdict)?;
        signed_by_elected(self.consensus.verify_momentum_producer(candidate))
    }

    fn receive_patch_key(
        overlay: &MomentumOverlay,
        bound: EmbeddedReceiveBoundKey,
        block: &AccountBlock,
    ) -> EmbeddedReceivePatchKey {
        let previous = overlay.get_patch(block.address, bound.previous);
        EmbeddedReceivePatchKey {
            bound,
            prev_patch_hash: previous.map_or(Hash::ZERO, |patch| patch.hash()),
            changes_hash: block.changes_hash,
            hash: block.hash,
        }
    }

    /// The first momentum of a branch with an embedded receive that is cooling down, and why it
    /// has to wait.
    fn first_cooling_down(
        &self,
        momentums: &[Arc<DetailedMomentum>],
    ) -> Option<(usize, ProtocolError)> {
        momentums.iter().enumerate().find_map(|(index, detailed)| {
            let momentum = &detailed.momentum;
            let mut receives = detailed
                .account_blocks
                .iter()
                .filter(|block| block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE);
            receives.find_map(|block| {
                let bound =
                    EmbeddedReceiveBoundKey::new(momentum.previous(), momentum.height, block)
                        .ok()?;
                let entry = self.embedded_receives.get_bound(&bound)?;
                let differs = block.changes_hash != entry.changes_hash || block.hash != entry.hash;
                if entry.has_deterministic && differs {
                    // Known to be wrong, so there is nothing to wait for.
                    return None;
                }
                // The patch before it may only exist once the momentum is being imported.
                let cached = || self.embedded_receives.has_patch(&bound, block);
                let until =
                    entry.wait_until(block, self.embedded_receives.current_time(), cached)?;
                Some((index, deferred_receive(block, until)))
            })
        })
    }

    /// Executes the momentum's blocks and the momentum on an overlay of its own, then commits it
    /// with its coalesced cache state (`MomentumVM.ApplyMomentum`). Nothing is committed if this
    /// fails, unless the state of the chain is uncertain. Returns the changes of the momentum.
    fn insert_momentum(
        &self,
        insert: &InsertGuard<'_>,
        detailed: &mut DetailedMomentum,
        frontier_before: HashHeight,
        preverified: Option<&PreverifiedMomentum>,
    ) -> Result<Option<Patch>, ProtocolError> {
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
    ) -> Result<Option<Patch>, ProtocolError> {
        let momentum_height = detailed.momentum.height;
        let momentum_id = detailed.momentum.identifier();
        let overlay = Arc::new(self.chain.momentum_overlay());
        let supervisor = self.supervisor.on_overlay(Arc::clone(&overlay));
        for (idx, block) in detailed.account_blocks.iter_mut().enumerate() {
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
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
                let bk = EmbeddedReceiveBoundKey::new(frontier_before, momentum_height, block)
                    .map_err(|err| {
                        account_block_failure(momentum_id, block.block_type, err.into())
                    })?;
                let pk = Self::receive_patch_key(&overlay, bk, block);
                bound_key = Some(bk);
                patch_key = Some(pk);

                if let Some(entry) = self.embedded_receives.get_bound(&bk) {
                    if entry.has_deterministic {
                        if block.changes_hash != entry.changes_hash {
                            let err = ProtocolError::wrap(
                                ProtocolError::from(VmError::AutoReceiveChangesHashMismatch),
                                format!(
                                    "expected {} but got {}",
                                    entry.changes_hash, block.changes_hash
                                ),
                            );
                            return Err(refused_block(momentum_id, block, err));
                        }
                        if block.hash != entry.hash {
                            let err = ProtocolError::wrap(
                                ProtocolError::from(VmError::AutoReceiveHashMismatch),
                                format!("expected {} but got {}", entry.hash, block.hash),
                            );
                            return Err(refused_block(momentum_id, block, err));
                        }
                    }

                    let dump = self.embedded_receives.get_patch(&pk);
                    let now = self.embedded_receives.current_time();
                    if let Some(until) = entry.wait_until(block, now, || dump.is_some()) {
                        return Err(deferred_receive(block, until));
                    }
                    if let Some(dump) = dump {
                        if let Err(err) =
                            supervisor.verify_block_in_momentum(block, momentum_height)
                        {
                            return Err(refused_block(momentum_id, block, err.into()));
                        }
                        if let Ok(patch) = Patch::from_dump(&dump) {
                            transaction = Some(AccountBlockTransaction {
                                block: block.clone(),
                                changes: Some(patch),
                            });
                        }
                    }
                }
            }

            let tx = match transaction {
                Some(tx) => tx,
                None => {
                    let block_flags = preverified.and_then(|pv| pv.block_flags_for(idx));
                    let (tx, method_failed) = match supervisor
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
                            return Err(refused_block(momentum_id, block, err.into()));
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

            if let Err(err) = overlay.add(insert, tx) {
                zerror!(
                    target: targets::PROTOCOL,
                    reason = %err,
                    account_block_header = ?block.header(),
                    "error while putting account-block on the momentum's overlay"
                );
                return Err(ProtocolError::from(err));
            }
        }

        let transaction = supervisor
            .apply_verified_momentum(detailed, preverified)
            .map_err(|err| validation_failure(ProtocolError::from(err)))?;
        let changes = transaction.changes.clone();

        if let Err(err) = self.chain.add_momentum_transaction(insert, transaction) {
            zerror!(
                target: targets::PROTOCOL,
                reason = %err,
                momentum_identifier = ?detailed.momentum.identifier(),
                "error while inserting momentum"
            );
            return Err(ProtocolError::from(err));
        }

        Ok(changes)
    }

    /// Refuses a gossiped block for what can be told without checking or executing it
    /// (`gossipTxFilteredAt`): whoever sends it has not paid for anything so far.
    fn screen_gossiped_block(&self, block: &AccountBlock) -> Result<(), ProtocolError> {
        let store = self
            .chain
            .get_frontier_momentum_store()
            .ok_or(ChainError::MomentumPoolClosed)?;
        if store
            .get_block_confirmation_height(block.hash)
            .is_ok_and(|height| height != 0)
        {
            return Err(ChainError::AccountHeightAlreadyConfirmed.into());
        }
        if is_embedded_address(block.address) {
            let frontier = store.get_frontier_identifier();
            let frontier_height = frontier.map_or(0, |frontier| frontier.height);
            let ack_height = block.momentum_acknowledged.height;
            if frontier_height.saturating_sub(ack_height) >= MAX_PEER_EMBEDDED_ACK_GAP {
                return Err(ProtocolError::msg(format!(
                    "refusing peer embedded account-block with stale momentum-acknowledged height {ack_height} (frontier {frontier_height})"
                )));
            }
        }
        self.chain.account_pool().screen_gossiped(&store, block)?;
        Ok(())
    }

    /// Checks a gossiped block and puts it into the pool, unless it is there already
    /// (`admitGossipTx`). Nothing is held while it is checked.
    fn admit_gossiped_block(
        &self,
        attempt: &AdmissionAttempt<'_>,
        block: &AccountBlock,
    ) -> Result<(), ProtocolError> {
        self.screen_gossiped_block(block)?;
        let transaction = self.supervisor.apply_block(&mut block.clone())?;
        attempt.insert(
            "Insert gossiped block in chain-bridge",
            transaction,
            PriceGrace::ParentMomentum,
        )?;
        Ok(())
    }

    /// Admits what it can of a gossip message, waiting `max_wait` in all however many blocks the
    /// message has, and only until `cancel` fires (`admitDeferredTxBatch`). With no time to wait
    /// at all it stops at the first block that would need some (`handleTxMsg`).
    fn admit_gossip(
        &self,
        blocks: &[AccountBlock],
        max_wait: Duration,
        cancel: &CancellationToken,
    ) -> GossipAdmission {
        let deadline = StdInstant::now() + max_wait;
        // One gossip message carries blocks of unrelated accounts, so a block that
        // fails says nothing about the ones behind it.
        let mut outcome = GossipAdmission::default();
        for (i, block) in blocks.iter().enumerate() {
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            let policy = AdmissionWaitPolicy {
                max_wait: deadline.saturating_duration_since(StdInstant::now()),
                cancel: Some(cancel),
                ..AdmissionWaitPolicy::default()
            };
            let admitted = self
                .chain
                .admit_account_block(policy, |attempt| self.admit_gossiped_block(attempt, block));
            match admitted {
                Ok(()) => outcome.admitted.push(i),
                Err(err)
                    if max_wait.is_zero()
                        && matches!(
                            err.chain_error(),
                            Some(ChainError::AdmissionReorgInProgress)
                        ) =>
                {
                    outcome.put_off = Some(i);
                    break;
                }
                Err(err) => {
                    zdebug!(
                        target: targets::PROTOCOL,
                        reason = %err,
                        account_block_header = ?block.header(),
                        "refused gossiped account-block"
                    );
                    // Not about this block: those behind it would hear the same.
                    let over = matches!(
                        err.chain_error(),
                        Some(
                            ChainError::AdmissionHalted(_)
                                | ChainError::MomentumPoolClosed
                                | ChainError::AdmissionCancelled
                                | ChainError::AdmissionCancelledDuringReorg
                        )
                    );
                    outcome.refusal.get_or_insert(err);
                    if over {
                        break;
                    }
                }
            }
        }
        outcome
    }
}

impl TxPool for ChainBridgeImpl {
    fn add_account_blocks(
        &self,
        blocks: &[AccountBlock],
        cancel: &CancellationToken,
    ) -> GossipAdmission {
        self.admit_gossip(blocks, MAX_ADMISSION_REORG_WAIT, cancel)
    }

    fn try_account_blocks(
        &self,
        blocks: &[AccountBlock],
        cancel: &CancellationToken,
    ) -> GossipAdmission {
        self.admit_gossip(blocks, Duration::ZERO, cancel)
    }

    fn reorg_running(&self) -> bool {
        self.chain.account_pool().reorg_window_open()
    }

    fn due_blocks(&self) -> DueBlocks {
        self.rebroadcaster.due_blocks().unwrap_or_else(|err| {
            zdebug!(
                target: targets::PROTOCOL,
                reason = %err,
                "can't tell which pending account-blocks to send again"
            );
            DueBlocks::default()
        })
    }

    fn sent_again(&self, due: &DueBlocks, reached: &dyn Fn(&Hash) -> bool) {
        self.rebroadcaster.sent(due, reached);
    }

    fn notify_after_momentum(&self, wake: Option<Arc<Notify>>) {
        self.rebroadcaster.notify_after_momentum(wake);
    }
}

impl ChainBridgeImpl {
    fn frontier_store(&self) -> Result<MomentumStore<Arc<PinnedStagedView>>, ProtocolError> {
        self.chain
            .get_frontier_momentum_store()
            .ok_or(ProtocolError::ShuttingDown)
    }
}

impl ChainManager for ChainBridgeImpl {
    fn dynamic_plasma_active(&self) -> bool {
        let sporks = &self.chain.params().spork_ids;
        self.chain.is_spork_active(&sporks.dynamic_plasma)
    }

    fn has_block(&self, hash: Hash) -> bool {
        // The index alone: a momentum can list thousands of account-blocks, and
        // this is asked for every hash a peer announces.
        self.frontier_store()
            .is_ok_and(|store| store.kv().has(&height_by_hash_key(hash)).unwrap_or(false))
    }

    fn get_block_hashes_from_hash(
        &self,
        hash: Hash,
        amount: u64,
    ) -> Result<Vec<Hash>, ProtocolError> {
        let store = self.frontier_store()?;
        let hashes = match store.get_momentum_header_by_hash(hash)? {
            Some(last) if amount > 0 => {
                hashes_between(&store, last.height.saturating_sub(amount - 1), last.height)?
            }
            _ => Vec::new(),
        };
        Ok(hashes)
    }

    fn get_block_hashes_from_number(
        &self,
        number: u64,
        amount: u64,
    ) -> Result<Vec<Hash>, ProtocolError> {
        if amount == 0 {
            return Ok(Vec::new());
        }
        let store = self.frontier_store()?;
        let frontier = store.get_frontier_identifier()?.height;
        let (first, last) = if (number, amount) == (0, 1) {
            (frontier.saturating_sub(MAX_HASH_FETCH as u64 - 1), frontier)
        } else {
            (number, number.saturating_add(amount - 1).min(frontier))
        };
        let mut hashes = hashes_between(&store, first, last)?;
        hashes.reverse();
        Ok(hashes)
    }

    fn get_block(&self, hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, ProtocolError> {
        Ok(read_served_momentum(&self.frontier_store()?, hash)?.map(Arc::new))
    }

    fn current_block(&self) -> Result<Momentum, ProtocolError> {
        self.frontier_store()?
            .get_frontier_momentum()?
            .ok_or_else(|| ProtocolError::msg("frontier momentum missing"))
    }

    fn status(&self) -> Result<(u64, Hash, Hash), ProtocolError> {
        let frontier = self.frontier_store()?.kv().frontier();
        Ok((
            frontier.height,
            frontier.hash,
            self.chain.get_genesis_momentum().hash,
        ))
    }

    fn insert_chain(&self, chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        let (idx, _moved, err) = self.insert_chain_inner(chain, None, false, false);
        (idx, err)
    }

    fn insert_chain_moved(
        &self,
        chain: &[Arc<DetailedMomentum>],
    ) -> (usize, bool, Option<ProtocolError>) {
        self.insert_chain_inner(chain, None, true, false)
    }

    fn insert_preverified_chain(
        &self,
        items: &[PreverifiedMomentum],
    ) -> (usize, bool, Option<ProtocolError>) {
        ChainBridgeImpl::insert_preverified_chain(self, items)
    }

    fn insert_relayed(
        &self,
        detailed: &Arc<DetailedMomentum>,
        preverify: &dyn Fn() -> Vec<PreverifiedMomentum>,
    ) -> Result<(), ProtocolError> {
        self.insert_relayed_momentum(detailed, preverify)
    }

    fn prefetch_hint(&self, detailed: &DetailedMomentum) {
        let pool = self.prefetch.get_or_init(|| {
            PrefetchPool::spawn(
                DEFAULT_PREFETCH_THREADS,
                self.chain.shared_frontier_view(),
                512,
            )
        });
        pool.hint_momentum(detailed);
    }

    fn drain_storage(&self) -> Result<(), ProtocolError> {
        self.chain.drain_storage().map_err(ProtocolError::from)
    }
}

/// `err` as a verdict on a momentum, unless it is a failure of this node.
fn verdict(err: VerifierError) -> ProtocolError {
    validation_failure(ProtocolError::from(err))
}

/// What the `answer` to the question whether the elected producer signed a momentum means for it.
fn signed_by_elected(answer: Result<bool, ConsensusError>) -> Result<(), ProtocolError> {
    match answer {
        Err(err) => Err(ProtocolError::from(verifier::internal_error(err))),
        Ok(false) => Err(verdict(VerifierError::MProducerInvalid)),
        Ok(true) => Ok(()),
    }
}

/// The hashes of the momentums at the heights from `first` to `last`, oldest first. Their content is
/// left alone: it can list thousands of account-blocks each.
fn hashes_between(
    store: &MomentumStore<impl KvRead>,
    first: u64,
    last: u64,
) -> Result<Vec<Hash>, ChainError> {
    let mut hashes = Vec::new();
    for height in first.max(1)..=last {
        let Some(header) = store.get_momentum_header_by_height(height)? else {
            break;
        };
        hashes.push(header.hash);
    }
    Ok(hashes)
}

/// The error for `block` of a momentum, which failed with `err`. What is wrong with the block is no
/// more than a detail of the refusal of the momentum, so it is logged like a gossiped one.
fn refused_block(momentum: HashHeight, block: &AccountBlock, err: ProtocolError) -> ProtocolError {
    let err = account_block_failure(momentum, block.block_type, err);
    let level = if err.is_uncommitted_body() {
        Level::DEBUG
    } else {
        Level::WARN
    };
    zlog!(
        level,
        target: targets::PROTOCOL,
        reason = %err,
        account_block_header = ?block.header(),
        "error while applying account-block"
    );
    err
}

/// The error for an embedded receive that may not be executed again before `until`.
fn deferred_receive(block: &AccountBlock, until: Instant) -> ProtocolError {
    zinfo!(
        target: targets::PROTOCOL,
        account_block_header = ?block.header(),
        retry_after = ?until,
        "deferring repeated historical reconstruction for embedded receive"
    );
    let cause = ProtocolError::msg(format!(
        "deferring repeated historical reconstruction for embedded receive {} until {:?}",
        fmt_account_header(block.header()),
        until
    ));
    ProtocolError::import_deferred(until, Some(cause))
}

/// Checks what the served account blocks commit to before any of them is
/// executed (go-zenon-v1 `verifyDetailedAccountBlockCommitments`): each block is
/// what its hash names, and each `ContractSend` is emitted by a
/// `ContractReceive` of the same embedded contract in `blocks`, once.
pub(crate) fn verify_account_block_commitments(
    blocks: &[AccountBlock],
    contract_receive_rules: bool,
    preverified: Option<&PreverifiedMomentum>,
) -> Result<(), VerifierError> {
    let hash_ok = |idx: usize, block: &AccountBlock| {
        preverified
            .and_then(|pv| pv.block_flags_for(idx))
            .and_then(|f| f.hash_result())
            .unwrap_or_else(|| block.compute_hash() == block.hash)
    };

    let mut descendants: HashSet<AccountHeader, RandomState> =
        HashSet::with_hasher(RandomState::new());
    for (idx, block) in blocks.iter().enumerate() {
        if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
            continue;
        }
        if block.hash.is_zero() {
            return Err(VerifierError::AbHashMissing);
        }
        if !hash_ok(idx, block) {
            return Err(VerifierError::AbHashInvalid);
        }
        if block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE {
            for d in &block.descendant_blocks.0 {
                if d.block_type == BLOCK_TYPE_CONTRACT_SEND && d.address == block.address {
                    descendants.insert(d.header());
                }
            }
        }
    }
    for (idx, block) in blocks.iter().enumerate() {
        if block.block_type != BLOCK_TYPE_CONTRACT_SEND {
            continue;
        }
        if block.hash.is_zero() {
            return Err(VerifierError::AbHashMissing);
        }
        let emitted = is_embedded_address(block.address) && descendants.remove(&block.header());
        // Below the rule height an emitted send may differ from what its hash names.
        if (!emitted || contract_receive_rules) && !hash_ok(idx, block) {
            return Err(VerifierError::AbHashInvalid);
        }
        if !emitted {
            return Err(VerifierError::AbTypeInvalidExternal);
        }
    }
    Ok(())
}

fn copy_account_blocks(blocks: &[AccountBlock]) -> Vec<AccountBlock> {
    blocks.iter().map(AccountBlock::copy).collect()
}

/// Shared implementation of `chainBridge.reject` with C3 anti-poisoning disposition.
///
/// - If `is_uncommitted_body_error(detailed, &cause)` -> returns non-poisoning
///   [`ProtocolError::UncommittedBody`] (`poisons_candidate_hash() == false`,
///   `quarantines_peer() == true`) WITHOUT inserting into `rejected`.
/// - If a verdict on something else than the header meets a served body that is not what its hashes
///   name (go-zenon-v1 `wrapIfBodyTampered`) -> returns [`ProtocolError::UncommittedBody`] as
///   well: another body may satisfy the same momentum.
/// - Otherwise -> returns [`ProtocolError::SideChainRejected`], and remembers the hash of the
///   momentum in `rejected` if that hash alone decides the verdict ([`decided_by_hash`]).
pub(crate) fn reject_with(
    rejected: &RejectedCandidates,
    detailed: &DetailedMomentum,
    cause: ProtocolError,
) -> ProtocolError {
    if is_uncommitted_body_error(detailed, &cause) {
        return ProtocolError::uncommitted_body(detailed.momentum.identifier(), cause);
    }
    // The header keeps its verdict whatever is served with it.
    if decided_by_hash(detailed, &cause) {
        rejected.add(detailed.momentum.hash);
    } else if verifier::body_tampered(&detailed.account_blocks) {
        return ProtocolError::uncommitted_body(detailed.momentum.identifier(), cause);
    }
    ProtocolError::side_chain_rejected(detailed.momentum.identifier(), cause)
}

/// Shared implementation of `chainBridge.rejectIfValidation`.
pub fn reject_if_validation_with(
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
pub(crate) mod tests;
