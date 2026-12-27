//! In-memory unconfirmed account-block pool layered over momentum-confirmed state
//! (`chain/account_pool.go`).
//!
//! v2 Architecture (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §4.3.5, §7.1):
//! - **Single `L4` mutex (`ap_mu: Mutex<PoolState>`)**: unifies `managers`, `dynamic_plasma`,
//!   `acknowledgement`, `acknowledgement_err`, `cache_at`, `spork_index`, and
//!   `oversized_reported: LruMap<Hash, ()>` (`cap = 1,024`) under ONE `L4` lock, eliminating the
//!   legacy `changes` vs `plasma` lock-order hazard.
//! - **C6 hash-flooding safety**: all address/hash maps use [`PeerHashMap`]/[`PeerHashSet`]
//!   (`RandomState` / SipHash-1-3).
//! - **Lock-free `uncommitted_count: AtomicUsize` IBD fast-path**: when `uncommitted_count == 0`,
//!   reads (`get_frontier_account_store`, `get_patch`, `get_new_momentum_content`) bypass `ap_mu`,
//!   `insert_momentum` skips manager rebuild/eviction, and `snapshot_uncommitted` skips
//!   `AccountManager` cloning while keeping DP, recency, and `StableAccountView` 100%
//!   observationally identical to the slow path.
//! - **`RS-02` [`StableAccountView`]**: read misses for addresses not in `managers` return a
//!   lightweight stable view directly without allocating or inserting a manager.
//! - **Atomic batch stack with explicit monotonic `batch_id: u64`**: groups `ContractReceive` +
//!   `descendant_blocks` atomically so `add`, `pop`, `rebase`, and replacement drop or preserve
//!   whole batches atomically with zero `Arc<dyn Db>` / `MergedDb` indirection.
//!
//! Admission, capacity and expiry follow go-zenon-v1 `internal/chain/account_pool.go`. They are
//! this node's policy, not consensus: a block of a momentum goes through
//! [`AccountPool::force_add_account_block_transaction`], which applies none of them.

use std::cmp::Ordering as CmpOrdering;
use std::collections::BTreeMap;
use std::ops::{Bound, Range};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use zenon_common::bytes::uint64_to_bytes;
use zenon_common::hash::{PeerHashMap, PeerHashSet};
use zenon_common::logs::targets;
use zenon_common::lru::LruMap;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{prefix_end, KvError, KvIter, KvRead};
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{is_embedded_address, Address, Hash, HashHeight};
use zenon_common::{zdebug, zerror, zinfo, zwarn};
use zenon_nom::{
    account_block_rlp_length, encode_momentum, AccountBlock, AccountBlockTransaction,
    DetailedMomentum, Momentum, MomentumContent, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_GENESIS_RECEIVE,
};
use zenon_pow::dp::{DpError, DynamicPlasma};
use zenon_store::{
    entry_by_height_key, height_by_hash_key, Patch, ENTRY_BY_HEIGHT_PREFIX,
    FRONTIER_IDENTIFIER_KEY, HEIGHT_BY_HASH_PREFIX,
};

use crate::account::AccountStore;
use crate::acknowledgement_recency::{
    check_opt_requirement, AcknowledgementRequirement, CacheStoreAt,
};
use crate::admission_fence::{AdmissionFence, AdmissionTicket, AdmissionWaitPolicy};
use crate::error::{is_acknowledgement_rejection, ChainError};
use crate::indexes::{SporkIndex, BIT_DYNAMIC_PLASMA};
use crate::interface::{InsertGuard, MomentumEventListener};
use crate::momentum::MomentumStore;
use crate::store::read_frontier_identifier;

/// Largest RLP-encoded `DetailedMomentum` that fits in a protocol message
/// (`chain.maxDetailedMomentumWireSize = 10 MiB - 2 MiB - 4 KiB = 8,384,512`).
pub const MAX_DETAILED_MOMENTUM_WIRE_SIZE: usize = 10 * 1024 * 1024 - 2 * 1024 * 1024 - 4096;

/// Number of distinct over-budget pending block hashes remembered to suppress repeated warnings
/// (`chain.oversizedReportMemory`).
pub const OVERSIZED_REPORT_MEMORY: usize = 1024;

/// Supplies the momentum-confirmed ("stable") state beneath [`AccountPool`] (`chain.Stable`).
pub trait Stable: Send + Sync {
    /// Returns a read-only view of `address`'s confirmed account KV (`[0x03]||addr[20]`).
    fn get_stable_account_kv(&self, address: Address) -> Arc<dyn KvRead + Send + Sync>;

    /// Returns a read-only [`MomentumStore`] at the committed frontier, or `None` if unavailable.
    fn get_frontier_momentum_store(&self) -> Option<MomentumStore<Arc<dyn KvRead + Send + Sync>>>;
}

// ============================================================================
// RS-02 StableAccountView, PooledAccountView, AccountKvView (zero Arc<dyn Db>)
// ============================================================================

/// Lightweight read-only view directly over an account's momentum-confirmed KV (`RS-02`).
/// Returned on read misses without allocating or inserting an entry in `AccountPool::managers`.
#[derive(Clone)]
pub struct StableAccountView {
    inner: Arc<dyn KvRead + Send + Sync>,
}

impl StableAccountView {
    /// Wraps a confirmed per-account [`KvRead`] handle.
    #[inline]
    pub fn new(inner: Arc<dyn KvRead + Send + Sync>) -> Self {
        Self { inner }
    }
}

impl KvRead for StableAccountView {
    #[inline]
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.inner.get(key)
    }

    #[inline]
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        self.inner.has(key)
    }

    #[inline]
    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        self.inner.iter_prefix(prefix)
    }
}

type OverlayMap = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

/// Immutable point-in-time read view merging an uncommitted account overlay over its confirmed
/// stable base (2-level lookup, O(1) `Arc` clone, bidirectional `DoubleEndedIterator`).
#[derive(Clone)]
pub struct PooledAccountView {
    stable: Arc<dyn KvRead + Send + Sync>,
    overlay: Arc<OverlayMap>,
}

impl PooledAccountView {
    #[inline]
    fn new(stable: Arc<dyn KvRead + Send + Sync>, overlay: Arc<OverlayMap>) -> Self {
        Self { stable, overlay }
    }
}

impl KvRead for PooledAccountView {
    #[inline]
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        if let Some(opt_v) = self.overlay.get(key) {
            return Ok(opt_v.clone());
        }
        self.stable.get(key)
    }

    #[inline]
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        if let Some(opt_v) = self.overlay.get(key) {
            return Ok(opt_v.is_some());
        }
        self.stable.has(key)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        let lower = Bound::Included(prefix.to_vec());
        let upper = match prefix_end(prefix) {
            Some(end) => Bound::Excluded(end),
            None => Bound::Unbounded,
        };
        let local: Vec<(Vec<u8>, Option<Vec<u8>>)> = self
            .overlay
            .range((lower, upper))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let base_iter = self.stable.iter_prefix(prefix)?;
        if local.is_empty() {
            return Ok(base_iter);
        }
        Ok(Box::new(MergedOverlayIter::new(local, base_iter)))
    }
}

/// Read-only account KV view returned by [`AccountPool`] (`RS-02`).
#[derive(Clone)]
pub enum AccountKvView {
    /// Directly backed by confirmed state (`0` pool manager allocation on read miss).
    Stable(StableAccountView),
    /// Immutable point-in-time snapshot of an uncommitted overlay layered over confirmed state.
    Pooled(PooledAccountView),
}

impl AccountKvView {
    /// Returns `true` when reading directly from confirmed state (`RS-02` fast-path).
    #[inline]
    pub fn is_stable(&self) -> bool {
        matches!(self, Self::Stable(_))
    }

    /// Returns `true` when layered over an uncommitted account overlay.
    #[inline]
    pub fn is_pooled(&self) -> bool {
        matches!(self, Self::Pooled(_))
    }
}

impl KvRead for AccountKvView {
    #[inline]
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        match self {
            Self::Stable(v) => v.get(key),
            Self::Pooled(v) => v.get(key),
        }
    }

    #[inline]
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        match self {
            Self::Stable(v) => v.has(key),
            Self::Pooled(v) => v.has(key),
        }
    }

    #[inline]
    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        match self {
            Self::Stable(v) => v.iter_prefix(prefix),
            Self::Pooled(v) => v.iter_prefix(prefix),
        }
    }
}

/// Concrete [`AccountStore`] handle returned by [`AccountPool`] read queries.
pub type PoolAccountStore = AccountStore<AccountKvView>;

type KvItem = Result<(Vec<u8>, Vec<u8>), KvError>;

struct PeekBothEnds<'a> {
    inner: KvIter<'a>,
    front: Option<KvItem>,
    back: Option<KvItem>,
}

impl<'a> PeekBothEnds<'a> {
    fn new(inner: KvIter<'a>) -> Self {
        Self {
            inner,
            front: None,
            back: None,
        }
    }

    fn peek_front(&mut self) -> Option<&KvItem> {
        if self.front.is_none() {
            self.front = self.inner.next().or_else(|| self.back.take());
        }
        self.front.as_ref()
    }

    fn next_front(&mut self) -> Option<KvItem> {
        if let Some(item) = self.front.take() {
            return Some(item);
        }
        self.inner.next().or_else(|| self.back.take())
    }

    fn peek_back(&mut self) -> Option<&KvItem> {
        if self.back.is_none() {
            self.back = self.inner.next_back().or_else(|| self.front.take());
        }
        self.back.as_ref()
    }

    fn next_back_item(&mut self) -> Option<KvItem> {
        if let Some(item) = self.back.take() {
            return Some(item);
        }
        self.inner.next_back().or_else(|| self.front.take())
    }
}

struct MergedOverlayIter<'a> {
    overlay: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    ov_front: usize,
    ov_back: usize,
    base: PeekBothEnds<'a>,
}

impl<'a> MergedOverlayIter<'a> {
    fn new(overlay: Vec<(Vec<u8>, Option<Vec<u8>>)>, base: KvIter<'a>) -> Self {
        let ov_back = overlay.len();
        Self {
            overlay,
            ov_front: 0,
            ov_back,
            base: PeekBothEnds::new(base),
        }
    }
}

impl Iterator for MergedOverlayIter<'_> {
    type Item = KvItem;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let has_ov = self.ov_front < self.ov_back;
            let base_key_cmp = match (has_ov, self.base.peek_front()) {
                (false, None) => return None,
                (false, Some(_)) => return self.base.next_front(),
                (true, None) => CmpOrdering::Less,
                (true, Some(Err(_))) => return self.base.next_front(),
                (true, Some(Ok((bk, _)))) => self.overlay[self.ov_front].0.as_slice().cmp(bk),
            };
            match base_key_cmp {
                CmpOrdering::Greater => return self.base.next_front(),
                CmpOrdering::Equal => {
                    let _ = self.base.next_front();
                    let idx = self.ov_front;
                    self.ov_front += 1;
                    let (k, opt_v) = std::mem::take(&mut self.overlay[idx]);
                    if let Some(v) = opt_v {
                        return Some(Ok((k, v)));
                    }
                }
                CmpOrdering::Less => {
                    let idx = self.ov_front;
                    self.ov_front += 1;
                    let (k, opt_v) = std::mem::take(&mut self.overlay[idx]);
                    if let Some(v) = opt_v {
                        return Some(Ok((k, v)));
                    }
                }
            }
        }
    }
}

impl DoubleEndedIterator for MergedOverlayIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        loop {
            let has_ov = self.ov_front < self.ov_back;
            let base_key_cmp = match (has_ov, self.base.peek_back()) {
                (false, None) => return None,
                (false, Some(_)) => return self.base.next_back_item(),
                (true, None) => CmpOrdering::Greater,
                (true, Some(Err(_))) => return self.base.next_back_item(),
                (true, Some(Ok((bk, _)))) => self.overlay[self.ov_back - 1].0.as_slice().cmp(bk),
            };
            match base_key_cmp {
                CmpOrdering::Less => return self.base.next_back_item(),
                CmpOrdering::Equal => {
                    let _ = self.base.next_back_item();
                    self.ov_back -= 1;
                    let idx = self.ov_back;
                    let (k, opt_v) = std::mem::take(&mut self.overlay[idx]);
                    if let Some(v) = opt_v {
                        return Some(Ok((k, v)));
                    }
                }
                CmpOrdering::Greater => {
                    self.ov_back -= 1;
                    let idx = self.ov_back;
                    let (k, opt_v) = std::mem::take(&mut self.overlay[idx]);
                    if let Some(v) = opt_v {
                        return Some(Ok((k, v)));
                    }
                }
            }
        }
    }
}

// ============================================================================
// Per-Address Atomic Batch Overlay Stack (`AccountManager` + `PoolLayer`)
// ============================================================================

#[derive(Clone)]
pub(crate) struct PoolLayer {
    /// Monotonic per-manager batch identifier grouping a `ContractReceive` + its descendants
    /// atomically so pop, rebase, and replacement drop or preserve entire batches atomically.
    pub(crate) batch_id: u64,
    /// Head block identifier (`transaction.block.identifier()`).
    pub(crate) identifier: HashHeight,
    /// Predecessor identifier (`transaction.block.previous()`).
    pub(crate) previous: HashHeight,
    /// Direct descendant block identifiers belonging to this atomic batch.
    pub(crate) descendant_ids: Vec<HashHeight>,
    /// Heights inserted into `AccountManager::blocks` by this batch.
    pub(crate) heights: Vec<u64>,
    /// Exact Go `Batch.Dump()` patch for `identifier` (caller changes + frontier writes).
    pub(crate) patch: Arc<Patch>,
    /// Cumulative overlay map over `stable` up to and including this batch.
    pub(crate) cumulative: Arc<OverlayMap>,
    /// Age and rebroadcast bookkeeping, kept while the batch stays pending.
    pub(crate) progress: LayerProgress,
}

/// Local bookkeeping of one pending batch; never sent, hashed or validated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LayerProgress {
    /// Committed momentum height at which the batch entered the pool.
    pub(crate) admitted_at: u64,
    /// Momentum height of the latest rebroadcast (`0` = never).
    pub(crate) rebroadcast_last_sent: u64,
    /// Rebroadcasts so far, capped by the caller's limit.
    pub(crate) rebroadcast_attempts: u8,
}

pub(crate) struct AccountManager {
    pub(crate) stable: Arc<dyn KvRead + Send + Sync>,
    pub(crate) stable_id: HashHeight,
    pub(crate) next_batch_id: u64,
    pub(crate) layers: Vec<PoolLayer>,
    pub(crate) blocks: PeerHashMap<u64, AccountBlock>,
    /// Momentum height at which the oldest pending batch became the oldest: the start of the
    /// expiry clock (`accountManager.headSinceHeight`). `0` never expires.
    pub(crate) head_since: u64,
    /// Position in [`PoolState::order`]; `0` for embedded contracts, which are never evicted.
    pub(crate) order_seq: u64,
    /// Incremented whenever `rebuild_locked` publishes a rebased manager so callers (and
    /// failure-isolation tests) can distinguish rebuilt entries from untouched ones.
    pub(crate) generation: u64,
    #[cfg(test)]
    pub(crate) hide_patches: bool,
}

impl AccountManager {
    pub(crate) fn new(stable: Arc<dyn KvRead + Send + Sync>) -> Result<Self, ChainError> {
        let stable_id = read_frontier_identifier(&*stable)?;
        Ok(Self {
            stable,
            stable_id,
            next_batch_id: 1,
            layers: Vec::new(),
            blocks: PeerHashMap::default(),
            head_since: 0,
            order_seq: 0,
            generation: 0,
            #[cfg(test)]
            hide_patches: false,
        })
    }

    /// Pending `(blocks, batches)`; a batch counts once however many descendants it has.
    #[inline]
    fn counts(&self) -> (usize, usize) {
        (self.blocks.len(), self.layers.len())
    }

    #[inline]
    pub(crate) fn frontier_identifier(&self) -> HashHeight {
        self.layers.last().map_or(self.stable_id, |l| l.identifier)
    }

    #[inline]
    pub(crate) fn frontier_view(&self) -> AccountKvView {
        match self.layers.last() {
            Some(top) => AccountKvView::Pooled(PooledAccountView::new(
                Arc::clone(&self.stable),
                Arc::clone(&top.cumulative),
            )),
            None => AccountKvView::Stable(StableAccountView::new(Arc::clone(&self.stable))),
        }
    }

    pub(crate) fn get_view(&self, identifier: HashHeight) -> Option<AccountKvView> {
        for layer in self.layers.iter().rev() {
            if layer.identifier == identifier || layer.descendant_ids.contains(&identifier) {
                return Some(AccountKvView::Pooled(PooledAccountView::new(
                    Arc::clone(&self.stable),
                    Arc::clone(&layer.cumulative),
                )));
            }
        }
        if identifier == self.stable_id {
            return Some(AccountKvView::Stable(StableAccountView::new(Arc::clone(
                &self.stable,
            ))));
        }
        None
    }

    pub(crate) fn get_patch(&self, identifier: HashHeight) -> Option<Patch> {
        #[cfg(test)]
        if self.hide_patches {
            return None;
        }
        for layer in self.layers.iter().rev() {
            if layer.identifier == identifier {
                return Some((*layer.patch).clone());
            }
            if layer.descendant_ids.contains(&identifier) {
                return Some(Patch::new());
            }
        }
        None
    }

    /// The state changes of the pending batch `identifier`, without the entries [`Self::push`]
    /// adds for its blocks (`chain.extractAccountStatePatch`).
    fn get_state_changes(&self, identifier: HashHeight) -> Option<Patch> {
        let mut changes = Patch::new();
        for (key, value) in self.get_patch(identifier)?.iter() {
            if [
                FRONTIER_IDENTIFIER_KEY,
                HEIGHT_BY_HASH_PREFIX,
                ENTRY_BY_HEIGHT_PREFIX,
            ]
            .iter()
            .any(|prefix| key.starts_with(prefix))
            {
                continue;
            }
            match value {
                Some(value) => changes.put(key, value),
                None => changes.delete(key),
            }
        }
        Some(changes)
    }

    #[cfg(test)]
    pub(crate) fn add(
        &mut self,
        transaction: &mut AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.push(transaction, LayerProgress::default())
    }

    /// Appends one atomic batch on top of the account's frontier.
    fn push(
        &mut self,
        transaction: &mut AccountBlockTransaction,
        progress: LayerProgress,
    ) -> Result<(), ChainError> {
        let mut patch = transaction.steal_changes();
        let commits = transaction.blocks();
        if commits.is_empty() {
            return Err(ChainError::Other("transaction has no commits".into()));
        }
        let previous = commits[0].previous();
        let head = commits[commits.len() - 1].identifier();
        let frontier_id = self.frontier_identifier();
        if previous != frontier_id {
            transaction.changes = Some(patch);
            return Err(ChainError::Other(format!(
                "can't insert identifier {head:?}. previous doesn't match with current frontier {frontier_id:?}"
            )));
        }

        let mut descendant_ids = Vec::with_capacity(commits.len().saturating_sub(1));
        let mut heights = Vec::with_capacity(commits.len());

        for (idx, commit) in commits.iter().enumerate() {
            let id = commit.identifier();
            let data = commit.serialize()?;
            patch.put(FRONTIER_IDENTIFIER_KEY, &id.serialize());
            patch.put(&height_by_hash_key(id.hash), &uint64_to_bytes(id.height));
            patch.put(&entry_by_height_key(id.height), &data);
            heights.push(commit.height);
            if idx + 1 < commits.len() {
                descendant_ids.push(id);
            }
        }

        let mut next_cum = self
            .layers
            .last()
            .map(|l| l.cumulative.as_ref().clone())
            .unwrap_or_default();
        for (k, opt_v) in patch.iter() {
            next_cum.insert(k.to_vec(), opt_v.map(|v| v.to_vec()));
        }

        let batch_id = self.next_batch_id;
        self.next_batch_id = self.next_batch_id.wrapping_add(1);

        self.layers.push(PoolLayer {
            batch_id,
            identifier: head,
            previous,
            descendant_ids,
            heights,
            patch: Arc::new(patch),
            cumulative: Arc::new(next_cum),
            progress,
        });

        let block = transaction.block.copy();
        let descendants: Vec<AccountBlock> = block
            .descendant_blocks
            .iter()
            .map(AccountBlock::copy)
            .collect();
        self.blocks.insert(block.height, block);
        for d in descendants {
            self.blocks.insert(d.height, d);
        }
        Ok(())
    }

    /// Atomically pops the top batch (`ContractReceive` + all descendants under its `batch_id`).
    pub(crate) fn pop(&mut self) -> Result<(), ChainError> {
        let Some(popped) = self.layers.pop() else {
            return Err(ChainError::Other("can't rollback stable db".into()));
        };
        let old_frontier = popped.identifier;
        let new_frontier = self.frontier_identifier();
        for height in popped.heights {
            self.blocks.remove(&height);
        }
        if let Some(start) = new_frontier.height.checked_add(1) {
            for height in start..=old_frontier.height {
                self.blocks.remove(&height);
            }
        }
        Ok(())
    }

    /// Atomically rebases pending batch layers onto `new_stable` without mutating `self` on error.
    pub(crate) fn rebase(
        &mut self,
        new_stable: Arc<dyn KvRead + Send + Sync>,
    ) -> Result<(), ChainError> {
        let new_stable_id = read_frontier_identifier(&*new_stable)?;
        let new_stable_height = new_stable_id.height;

        if new_stable_height < self.stable_id.height {
            return Err(ChainError::Other(format!(
                "rebase: new stable height {new_stable_height} is below current stable height {}; no mutation has occurred",
                self.stable_id.height
            )));
        }

        // Check for a conflicting version at `new_stable_height`.
        if self.stable_id.height == new_stable_height && self.stable_id != new_stable_id {
            return Err(ChainError::Other(format!(
                "rebase: new stable frontier {new_stable_id:?} conflicts with existing version {:?} at same height; no mutation has occurred",
                self.stable_id
            )));
        }
        for layer in &self.layers {
            if layer.identifier.height == new_stable_height && layer.identifier != new_stable_id {
                return Err(ChainError::Other(format!(
                    "rebase: new stable frontier {new_stable_id:?} conflicts with existing version {:?} at same height; no mutation has occurred",
                    layer.identifier
                )));
            }
            for &desc_id in &layer.descendant_ids {
                if desc_id.height == new_stable_height && desc_id != new_stable_id {
                    return Err(ChainError::Other(format!(
                        "rebase: new stable frontier {new_stable_id:?} conflicts with existing version {desc_id:?} at same height; no mutation has occurred"
                    )));
                }
            }
        }

        let frontier_id = self.frontier_identifier();
        if new_stable_height > frontier_id.height && !self.layers.is_empty() {
            return Err(ChainError::Other(format!(
                "rebase: new stable {new_stable_id:?} is above the frontier {frontier_id:?} and is not a known version; no mutation has occurred"
            )));
        }

        // Split layers into confirmed (identifier.height <= new_stable_height) and surviving.
        let mut surviving_start = 0usize;
        while surviving_start < self.layers.len()
            && self.layers[surviving_start].identifier.height <= new_stable_height
        {
            surviving_start += 1;
        }

        // Validate contiguous chaining and zero partial-batch splits BEFORE mutating `self`.
        let mut expected_prev = new_stable_id;

        for layer in &self.layers[surviving_start..] {
            if layer.previous != expected_prev {
                return Err(ChainError::Other(format!(
                    "rebase: pending version {:?} previous {:?} does not match {:?}; no mutation has occurred",
                    layer.identifier, layer.previous, expected_prev
                )));
            }
            expected_prev = layer.identifier;
        }

        self.retain_batches(
            surviving_start..self.layers.len(),
            new_stable,
            new_stable_id,
        );
        Ok(())
    }

    /// Keeps only the pending batches `range`, on top of `stable`, which the first of them must
    /// link to.
    fn retain_batches(
        &mut self,
        range: Range<usize>,
        stable: Arc<dyn KvRead + Send + Sync>,
        stable_id: HashHeight,
    ) {
        self.layers.truncate(range.end);
        if range.start > 0 {
            let mut cumulative = OverlayMap::new();
            self.layers = self
                .layers
                .drain(range.start..)
                .map(|layer| {
                    for (k, opt_v) in layer.patch.iter() {
                        cumulative.insert(k.to_vec(), opt_v.map(|v| v.to_vec()));
                    }
                    PoolLayer {
                        batch_id: layer.batch_id,
                        cumulative: Arc::new(cumulative.clone()),
                        ..layer
                    }
                })
                .collect();
        }
        self.stable = stable;
        self.stable_id = stable_id;
        let top = self.frontier_identifier().height;
        self.blocks
            .retain(|&height, _| height > stable_id.height && height <= top);
    }

    #[cfg(test)]
    pub(crate) fn block_by_height(&self, height: u64) -> Result<AccountBlock, ChainError> {
        self.blocks
            .get(&height)
            .map(AccountBlock::copy)
            .ok_or(ChainError::BlockHeightNotFound)
    }

    /// Returns an independent clone sharing immutable `Arc` snapshots and `Patch` payloads.
    pub(crate) fn clone_manager(&self) -> Self {
        let mut blocks =
            PeerHashMap::with_capacity_and_hasher(self.blocks.len(), Default::default());
        for (&height, block) in &self.blocks {
            blocks.insert(height, block.copy());
        }
        Self {
            stable: Arc::clone(&self.stable),
            stable_id: self.stable_id,
            next_batch_id: self.next_batch_id,
            layers: self.layers.clone(),
            blocks,
            head_since: self.head_since,
            order_seq: self.order_seq,
            generation: self.generation,
            #[cfg(test)]
            hide_patches: self.hide_patches,
        }
    }
}

// ============================================================================
// UncommittedSnapshot & PoolState (single L4 mutex)
// ============================================================================

enum SnapshotKind {
    /// IBD fast-path snapshot captured when `managers.is_empty()` (`0` clones, `0` HashMaps).
    EmptyPool(Vec<Address>),
    Captured(PeerHashMap<Address, Option<AccountManager>>),
}

/// Captures independent clones of the pool managers for a set of addresses so mutations can be
/// undone after a failed insertion (`chain.UncommittedSnapshot`).
pub struct UncommittedSnapshot {
    kind: SnapshotKind,
    /// Taken while a reorg was running, so of a pool in an intermediate state.
    during_reorg: bool,
}

/// The pool as it was when the running reorg started (`AccountPool.BeginReorgWindow`).
pub(crate) struct ReorgWindow {
    /// Committed momentum at that time, if it could be read.
    frontier: Option<HashHeight>,
    managers: PeerHashMap<Address, AccountManager>,
    /// Index of the first batch of an account that is still pending for readers; 0 if absent.
    first_listed: PeerHashMap<Address, usize>,
}

impl ReorgWindow {
    /// Stops listing what a momentum with `blocks` confirmed or put another block in place of
    /// (`AccountPool.reconcileMomentumCommittedAt`).
    fn confirm(&mut self, blocks: &[AccountBlock]) {
        let mut confirmed: PeerHashMap<Address, HashHeight> = PeerHashMap::default();
        for block in blocks {
            let highest = confirmed.entry(block.address).or_default();
            if block.height > highest.height {
                *highest = block.identifier();
            }
        }
        for (address, confirmed) in confirmed {
            let Some(manager) = self.managers.get(&address) else {
                continue;
            };
            let first = self.first_listed.entry(address).or_default();
            *first += manager.layers[*first..]
                .iter()
                .take_while(|layer| layer.identifier.height <= confirmed.height)
                .count();
            if manager
                .layers
                .get(*first)
                .is_some_and(|layer| layer.previous != confirmed)
            {
                *first = manager.layers.len();
            }
        }
    }

    /// The pending blocks of `address` above `confirmed_height`, for readers.
    fn listed(&self, address: Address, confirmed_height: u64) -> Vec<AccountBlock> {
        let Some(manager) = self.managers.get(&address) else {
            return Vec::new();
        };
        let first = self.first_listed.get(&address).copied().unwrap_or(0);
        manager.layers[first..]
            .iter()
            .flat_map(|layer| &layer.heights)
            .filter(|&&height| height > confirmed_height)
            .filter_map(|height| manager.blocks.get(height))
            .map(AccountBlock::copy)
            .collect()
    }
}

/// Price floor a user block must meet when it is appended to its account's pending chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceGrace {
    /// Only the frontier momentum's prices.
    Strict,
    /// Also the prices of the frontier's parent. For gossip: a block sent just before the price
    /// rose reaches this node just after, and refusing it would lose it.
    ParentMomentum,
}

/// Which rules an insertion is subject to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    /// A block of a momentum being applied: only its link to the account chain is checked.
    Forced,
    /// A block from a user, a peer or this node: every pool rule applies.
    Checked {
        grace: PriceGrace,
        /// Taken before the block was checked; `None` from callers that hold no ticket.
        ticket: Option<AdmissionTicket>,
    },
}

/// A pending block and the committed momentum height at which it entered the pool
/// (`chain.UncommittedBlockMeta`).
#[derive(Debug, Clone)]
pub struct UncommittedBlockMeta {
    pub block: AccountBlock,
    pub admitted_at_height: u64,
}

/// What a rebroadcaster needs to know about a user account's oldest pending block, without
/// copying the block (`chain.UncommittedHeadPeek`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UncommittedHeadPeek {
    pub address: Address,
    pub hash: Hash,
    pub height: u64,
    pub momentum_acknowledged: HashHeight,
    pub fused_plasma: u64,
    pub difficulty: u64,
    pub base_plasma: u64,
    pub admitted_at_height: u64,
    pub rebroadcast_last_sent: u64,
    pub rebroadcast_attempts: u8,
}

/// Names a user account's oldest pending block (`chain.UncommittedHeadRef`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UncommittedHeadRef {
    pub address: Address,
    pub hash: Hash,
}

pub(crate) struct PoolState {
    pub(crate) managers: PeerHashMap<Address, AccountManager>,
    /// User accounts in `managers` by the order they entered the pool, oldest first
    /// (`AccountPool.evictOrder`).
    order: BTreeMap<u64, Address>,
    last_order_seq: u64,
    /// Set while a reorg is running.
    window: Option<ReorgWindow>,
    /// The last [`AccountPool::prune_after_rollback_locked`] could not read all it needed.
    prune_again: bool,
    pub(crate) dynamic_plasma: Option<DynamicPlasma>,
    pub(crate) cache_at: Option<CacheStoreAt>,
    pub(crate) spork_index: Option<Arc<SporkIndex>>,
    pub(crate) acknowledgement: Option<AcknowledgementRequirement>,
    pub(crate) acknowledgement_err: Option<Arc<ChainError>>,
    pub(crate) oversized_reported: LruMap<Hash, ()>,
    #[cfg(test)]
    pub(crate) warning_sink: Option<Vec<String>>,
}

impl PoolState {
    /// Stores `manager`, keeping its place in the eviction order if it already had one.
    fn attach_manager(&mut self, address: Address, mut manager: AccountManager) {
        self.detach_manager(address);
        if !is_embedded_address(address) {
            if manager.order_seq == 0 {
                self.last_order_seq += 1;
                manager.order_seq = self.last_order_seq;
            }
            self.order.insert(manager.order_seq, address);
        }
        self.managers.insert(address, manager);
    }

    fn detach_manager(&mut self, address: Address) -> Option<AccountManager> {
        let manager = self.managers.remove(&address)?;
        self.order.remove(&manager.order_seq);
        Some(manager)
    }
}

/// Concrete in-memory account-block pool layering per-address atomic batch overlays on top of a
/// [`Stable`] momentum-confirmed state (`chain.accountPool`).
pub struct AccountPool {
    stable: Arc<dyn Stable>,
    params: Arc<ProtocolParams>,
    /// Single `L4` mutex protecting all mutable pool state, DP context, recency rule, and
    /// oversized-report LRU (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1).
    pub(crate) ap_mu: Mutex<PoolState>,
    /// Exact count of uncommitted blocks currently held across all managers; enables the
    /// lock-free `uncommitted_count == 0` IBD fast-path.
    uncommitted_count: AtomicUsize,
    /// Pending batches across all managers, what the pool-wide block cap counts
    /// (`AccountPool.totalBlocks`). Written only under `ap_mu`.
    uncommitted_batches: AtomicUsize,
    /// Changes under `ap_mu`, together with `PoolState::window`.
    fence: AdmissionFence,
}

/// Type alias preserving the v1 name for ergonomic migration.
pub type AccountPoolImpl = AccountPool;

impl AccountPool {
    /// Creates a standalone [`AccountPool`] with default Alphanet [`ProtocolParams`]
    /// (`chain.NewAccountPool`).
    pub fn new(stable: Arc<dyn Stable>) -> Arc<Self> {
        Self::with_params(stable, Arc::new(ProtocolParams::default()))
    }

    /// Creates a standalone [`AccountPool`] with explicit [`ProtocolParams`].
    pub fn with_params(stable: Arc<dyn Stable>, params: Arc<ProtocolParams>) -> Arc<Self> {
        Arc::new(Self {
            stable,
            params,
            ap_mu: Mutex::with_rank(
                PoolState {
                    managers: PeerHashMap::default(),
                    order: BTreeMap::new(),
                    last_order_seq: 0,
                    window: None,
                    prune_again: false,
                    dynamic_plasma: None,
                    cache_at: None,
                    spork_index: None,
                    acknowledgement: None,
                    acknowledgement_err: None,
                    oversized_reported: LruMap::new(OVERSIZED_REPORT_MEMORY),
                    #[cfg(test)]
                    warning_sink: None,
                },
                lock_rank::L4,
            ),
            uncommitted_count: AtomicUsize::new(0),
            uncommitted_batches: AtomicUsize::new(0),
            fence: AdmissionFence::new(),
        })
    }

    /// Wires the chain-cache lookup used by the acknowledgement recency rule (`ap.cacheAt`).
    pub fn set_cache_at(&self, cache_at: Option<CacheStoreAt>) {
        self.ap_mu.lock().cache_at = cache_at;
    }

    /// Wires an optional in-RAM [`SporkIndex`] for O(1) lock-free pre-DP checks during IBD.
    pub fn set_spork_index(&self, spork_index: Option<Arc<SporkIndex>>) {
        self.ap_mu.lock().spork_index = spork_index;
    }

    /// Returns the total number of uncommitted account blocks currently buffered in the pool
    /// (lock-free `AtomicUsize::load(Acquire)`).
    #[inline]
    pub fn uncommitted_count(&self) -> usize {
        self.uncommitted_count.load(Ordering::Acquire)
    }

    /// Returns the number of addresses currently holding an active pool manager.
    #[inline]
    pub fn pooled_address_count(&self) -> usize {
        self.ap_mu.lock().managers.len()
    }

    /// Returns the number of atomic uncommitted batches buffered for `address` (`0` if absent).
    pub fn batch_count(&self, address: Address) -> usize {
        if self.uncommitted_count.load(Ordering::Acquire) == 0 {
            return 0;
        }
        self.ap_mu
            .lock()
            .managers
            .get(&address)
            .map_or(0, |m| m.layers.len())
    }

    /// Atomically pops the top uncommitted batch for `address` (removing the manager when empty).
    pub fn pop_address(
        &self,
        _insert_guard: &InsertGuard<'_>,
        address: Address,
    ) -> Result<(), ChainError> {
        let mut state = self.ap_mu.lock();
        let Some(manager) = state.managers.get_mut(&address) else {
            return Err(ChainError::Other("can't rollback stable db".into()));
        };
        manager.pop()?;
        if manager.blocks.is_empty() && manager.layers.is_empty() {
            state.detach_manager(address);
        }
        self.sync_uncommitted_count(&state);
        Ok(())
    }

    /// Recounts every manager; for changes that may touch any number of accounts.
    fn sync_uncommitted_count(&self, state: &PoolState) {
        let (blocks, batches) = state
            .managers
            .values()
            .map(AccountManager::counts)
            .fold((0, 0), |sum, n| (sum.0 + n.0, sum.1 + n.1));
        self.uncommitted_count.store(blocks, Ordering::Release);
        self.uncommitted_batches.store(batches, Ordering::Release);
    }

    /// Accounts for one manager going from `before` to `after`, both as [`AccountManager::counts`],
    /// so that a single admission does not cost a walk over the whole pool.
    fn adjust_uncommitted_count(&self, before: (usize, usize), after: (usize, usize)) {
        for (total, before, after) in [
            (&self.uncommitted_count, before.0, after.0),
            (&self.uncommitted_batches, before.1, after.1),
        ] {
            // Only ever written under `ap_mu`, so load + store is not a lost update.
            let next = total.load(Ordering::Acquire) + after - before;
            total.store(next, Ordering::Release);
        }
    }

    /// Recomputes the cached Dynamic Plasma pricing context from the committed frontier momentum
    /// (`ap.refreshDynamicPlasma`).
    ///
    /// Reads the frontier store OUTSIDE `ap_mu` (`L4`) before publishing under `ap_mu`.
    pub fn refresh_dynamic_plasma(&self) {
        let spork_index = self.ap_mu.lock().spork_index.clone();
        let plasma = self.compute_dynamic_plasma_with(spork_index.as_deref());
        self.ap_mu.lock().dynamic_plasma = plasma;
    }

    /// Reads the acknowledgement recency rule for the committed frontier so inserts after start-up
    /// are checked before the first momentum event (`ap.primeAcknowledgement`).
    pub fn prime_acknowledgement(&self) {
        let mut state = self.ap_mu.lock();
        self.refresh_acknowledgement_locked(&mut state);
    }

    fn compute_dynamic_plasma_with(
        &self,
        spork_index: Option<&SporkIndex>,
    ) -> Option<DynamicPlasma> {
        if let Some(si) = spork_index {
            if !si.is_frontier_active(BIT_DYNAMIC_PLASMA) {
                return None;
            }
        }
        let store = self.stable.get_frontier_momentum_store()?;
        if spork_index.is_none() {
            let active = match store.is_spork_active(&self.params.spork_ids.dynamic_plasma) {
                Ok(v) => v,
                Err(err) => {
                    zwarn!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        reason = %err,
                        "using legacy plasma-ratio comparator"
                    );
                    return None;
                }
            };
            if !active {
                return None;
            }
        }
        let previous = match store.get_frontier_momentum() {
            Ok(Some(m)) => m,
            Ok(None) => {
                zwarn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = "frontier momentum is nil",
                    "using legacy plasma-ratio comparator"
                );
                return None;
            }
            Err(err) => {
                zwarn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "using legacy plasma-ratio comparator"
                );
                return None;
            }
        };
        let config = match store.get_plasma_variables() {
            Ok(c) => c,
            Err(err) => {
                zwarn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "using legacy plasma-ratio comparator"
                );
                return None;
            }
        };
        Some(DynamicPlasma::new(&previous, config))
    }

    /// Returns the existing pooled [`AccountManager`] for `address`, if any, without opening a
    /// stable KV or allocating an empty manager on a miss (`RS-02`).
    #[inline]
    fn lookup_account_manager_locked(
        state: &PoolState,
        address: Address,
    ) -> Option<&AccountManager> {
        state.managers.get(&address)
    }

    pub(crate) fn get_account_manager_locked<'a>(
        &self,
        state: &'a mut PoolState,
        address: Address,
    ) -> Result<&'a mut AccountManager, ChainError> {
        if !state.managers.contains_key(&address) {
            let stable_kv = self.stable.get_stable_account_kv(address);
            state.attach_manager(address, AccountManager::new(stable_kv)?);
        }
        Ok(state
            .managers
            .get_mut(&address)
            .expect("manager was just attached"))
    }

    /// Returns a lightweight read-only [`PoolAccountStore`] directly over `address`'s confirmed
    /// state without allocating or touching `managers` (`RS-02`).
    pub fn get_stable_account_store(&self, address: Address) -> PoolAccountStore {
        let stable_kv = self.stable.get_stable_account_kv(address);
        AccountStore::new(
            address,
            AccountKvView::Stable(StableAccountView::new(stable_kv)),
        )
    }

    pub(crate) fn get_frontier_account_store_locked(
        &self,
        state: &PoolState,
        address: Address,
    ) -> PoolAccountStore {
        let Some(manager) = Self::lookup_account_manager_locked(state, address) else {
            return self.get_stable_account_store(address);
        };
        AccountStore::new(address, manager.frontier_view())
    }

    /// Checks that `previous` is a point the pending chain can be cut at.
    ///
    /// `previous` MUST land on either the stable base or an existing atomic batch head;
    /// forking strictly inside a multi-block ContractReceive+descendants layer cannot be
    /// popped atomically and must be refused BEFORE mutating the pool (Bend pool_recency Laws 8/10).
    fn check_fork_point_locked(
        state: &PoolState,
        address: Address,
        previous: HashHeight,
    ) -> Result<(), ChainError> {
        let is_batch_boundary =
            Self::lookup_account_manager_locked(state, address).is_some_and(|mgr| {
                previous == mgr.stable_id
                    || mgr.layers.iter().any(|layer| layer.identifier == previous)
            });
        if !is_batch_boundary {
            return Err(ChainError::AccountBlockGap);
        }
        Ok(())
    }

    fn higher_priority_with_dp(
        plasma: Option<DynamicPlasma>,
        a: &AccountBlock,
        b: &AccountBlock,
    ) -> Result<(), ChainError> {
        if let Some(dp) = plasma {
            return higher_priced_block(dp, a, b);
        }

        let a_lhs = u128::from(a.total_plasma) * u128::from(b.base_plasma);
        let b_rhs = u128::from(b.total_plasma) * u128::from(a.base_plasma);
        if a_lhs < b_rhs {
            return Err(ChainError::BlockPriceWorse);
        } else if a_lhs == b_rhs && a.hash.bytes() >= b.hash.bytes() {
            return Err(ChainError::ForkLostTieBreak);
        }
        Ok(())
    }

    /// Reports whether `a` has strictly higher replacement priority than `b` under the current
    /// pricing regime (Dynamic Plasma if active, else legacy plasma ratio with `<` hash tie-break).
    pub fn higher_priority(&self, a: &AccountBlock, b: &AccountBlock) -> Result<(), ChainError> {
        let plasma = self.ap_mu.lock().dynamic_plasma;
        Self::higher_priority_with_dp(plasma, a, b)
    }

    /// Applies the momentum-acknowledged recency rule to a block entering the pool.
    ///
    /// A rule that could not be read is read again for every block, so one failed read does not
    /// keep refusing user blocks until the next momentum.
    fn check_acknowledgement_locked(
        &self,
        state: &mut PoolState,
        block: &AccountBlock,
    ) -> Result<(), ChainError> {
        if is_embedded_address(block.address) {
            return Ok(());
        }
        if state.acknowledgement_err.is_some() {
            self.refresh_acknowledgement_locked(state);
        }
        if let Some(ref err) = state.acknowledgement_err {
            return Err(ChainError::Shared(Arc::clone(err)));
        }
        check_opt_requirement(state.acknowledgement.as_mut(), block)
    }

    /// Prices of the frontier's parent momentum, under the frontier's plasma configuration
    /// (`MomentumStore.FrontierParentPrices`). `None` when there is no readable parent.
    fn parent_dynamic_plasma(&self, frontier_plasma: DynamicPlasma) -> Option<DynamicPlasma> {
        let store = self.stable.get_frontier_momentum_store()?;
        let frontier = store.get_frontier_momentum().ok()??;
        if frontier.height <= 1 {
            return None;
        }
        let parent = store.get_momentum_by_height(frontier.height - 1).ok()??;
        (parent.hash == frontier.previous_hash)
            .then(|| DynamicPlasma::new(&parent, *frontier_plasma.config()))
    }

    /// Refuses a user block that pays less than the floor price: it could never be confirmed
    /// at the current price and would only block its account until it expires.
    fn check_append_price_locked(
        &self,
        state: &PoolState,
        block: &AccountBlock,
        grace: PriceGrace,
    ) -> Result<(), ChainError> {
        let Some(plasma) = state.dynamic_plasma else {
            return Ok(());
        };
        if block.base_plasma == 0 || plasma.valid_price(block) {
            return Ok(());
        }
        if grace == PriceGrace::ParentMomentum
            && self
                .parent_dynamic_plasma(plasma)
                .is_some_and(|parent| parent.valid_price(block))
        {
            return Ok(());
        }
        Err(ChainError::BlockPriceTooSmall)
    }

    pub(crate) fn check_uncommitted_blocks_count_locked(
        &self,
        state: &PoolState,
        address: Address,
    ) -> Result<(), ChainError> {
        let pending = state
            .managers
            .get(&address)
            .map_or(0, |manager| manager.layers.len() as u64);
        if pending >= self.params.max_uncommitted_blocks_per_account {
            return Err(ChainError::UncommittedPoolFull);
        }
        Ok(())
    }

    /// Makes room for one more block of the user account `incoming` under the pool-wide caps by
    /// dropping whole user accounts, oldest first (`AccountPool.evictForUserAdmissionLocked`).
    ///
    /// Embedded contracts count against the caps but are never dropped. If dropping every other
    /// user account were not enough, nothing is dropped and the block is refused.
    fn make_room_for_user_block_locked(
        &self,
        state: &mut PoolState,
        incoming: Address,
    ) -> Result<(), ChainError> {
        let needs_account = !state.managers.contains_key(&incoming);
        let mut accounts = state.managers.len();
        let mut batches = self.uncommitted_batches.load(Ordering::Acquire);
        let full = |accounts: usize, batches: usize| {
            (needs_account && accounts >= self.params.max_uncommitted_accounts)
                || batches >= self.params.max_uncommitted_blocks_total
        };

        let mut victims = Vec::new();
        for &address in state.order.values() {
            if !full(accounts, batches) {
                break;
            }
            if address == incoming {
                continue;
            }
            let Some(manager) = state.managers.get(&address) else {
                continue;
            };
            victims.push(address);
            accounts -= 1;
            batches -= manager.layers.len();
        }
        if full(accounts, batches) {
            return Err(ChainError::UncommittedPoolFull);
        }
        for address in victims {
            self.evict_account_locked(state, address, "account pool is full");
        }
        Ok(())
    }

    fn evict_account_locked(&self, state: &mut PoolState, address: Address, reason: &str) {
        let Some(manager) = state.detach_manager(address) else {
            return;
        };
        self.adjust_uncommitted_count(manager.counts(), (0, 0));
        zinfo!(
            target: targets::CHAIN,
            module = "account-pool",
            address = %address,
            num_uncommitted = manager.blocks.len(),
            head_since = manager.head_since,
            reason = reason,
            "evicting pending account-blocks"
        );
    }

    /// Drops user accounts whose oldest pending block has not been confirmed for
    /// `uncommitted_user_block_ttl` momentums (`AccountPool.pruneExpiredLocked`).
    ///
    /// Only under Dynamic Plasma, where a block below a rising price floor would otherwise stay,
    /// and block its account, forever.
    fn evict_expired_user_accounts_locked(&self, state: &mut PoolState, frontier_height: u64) {
        let ttl = self.params.uncommitted_user_block_ttl;
        if ttl == 0 || frontier_height <= 1 || state.dynamic_plasma.is_none() {
            return;
        }
        let expired: Vec<Address> = state
            .order
            .values()
            .copied()
            .filter(|address| {
                state.managers.get(address).is_some_and(|manager| {
                    manager.head_since != 0
                        && frontier_height.saturating_sub(manager.head_since) >= ttl
                })
            })
            .collect();
        for address in expired {
            self.evict_account_locked(state, address, "unconfirmed for too long");
        }
    }

    pub(crate) fn add_account_block_transaction_locked(
        &self,
        state: &mut PoolState,
        transaction: AccountBlockTransaction,
        admission: Admission,
    ) -> Result<(), ChainError> {
        let address = transaction.block.address;
        let header = transaction.block.header();
        let before = state
            .managers
            .get(&address)
            .map_or((0, 0), AccountManager::counts);
        let res = self.insert_transaction_locked(state, transaction, admission);

        let after = state
            .managers
            .get(&address)
            .map_or((0, 0), AccountManager::counts);
        self.adjust_uncommitted_count(before, after);
        if after.1 == 0 {
            state.detach_manager(address);
        }
        match res {
            Ok(()) => zinfo!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?header,
                forced = (admission == Admission::Forced),
                "inserted account-block"
            ),
            Err(ref err) => zinfo!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?header,
                reason = %err,
                "failed to insert account-block-transaction"
            ),
        }
        res
    }

    /// Checks run in go-zenon-v1's order, so that a block breaking several rules is refused with
    /// the same error (`AccountPool.addAccountBlockTransaction`).
    fn insert_transaction_locked(
        &self,
        state: &mut PoolState,
        mut transaction: AccountBlockTransaction,
        admission: Admission,
    ) -> Result<(), ChainError> {
        let force_add = admission == Admission::Forced;
        let address = transaction.block.address;
        let identifier = transaction.block.identifier();
        let previous = check_block_links(&transaction.block)?;
        let is_user = !is_embedded_address(address);
        match admission {
            // The reorg itself inserts the blocks of the momentums it applies.
            Admission::Forced => self.admission_halted_error().map_or(Ok(()), Err)?,
            Admission::Checked { ticket, .. } => self.fence.validate(ticket)?,
        }

        let committed = self.get_stable_account_store(address).identifier()?;
        if previous.height < committed.height {
            return Err(ChainError::AccountHeightAlreadyConfirmed);
        }
        if !force_add {
            self.check_acknowledgement_locked(state, &transaction.block)?;
        }

        let admitted_at = self.committed_frontier().map_or(0, |id| id.height);
        let progress = LayerProgress {
            admitted_at,
            ..LayerProgress::default()
        };
        let frontier = self.get_frontier_account_store_locked(state, address);

        // Fast-forward insert on top of chain.
        if previous == frontier.identifier()? {
            if let Admission::Checked { grace, .. } = admission {
                if is_user {
                    self.check_append_price_locked(state, &transaction.block, grace)?;
                    self.check_uncommitted_blocks_count_locked(state, address)?;
                    self.make_room_for_user_block_locked(state, address)?;
                }
            }
            let manager = self.get_account_manager_locked(state, address)?;
            if manager.layers.is_empty() {
                manager.head_since = admitted_at;
            }
            return manager.push(&mut transaction, progress);
        }

        // Already inserted check. Comes before the fork point check: applying a momentum adds the
        // descendants of a pending batch again on their own.
        let true_block = frontier.by_height(identifier.height)?;
        let is_same_identifier = true_block
            .as_ref()
            .is_some_and(|tb| tb.identifier() == identifier);
        if is_same_identifier {
            let true_block = true_block
                .as_ref()
                .filter(|tb| tb.previous() == previous)
                .ok_or(ChainError::AccountBlockGap)?;
            if force_add {
                if true_block.equal_bytes(&transaction.block) {
                    return Ok(());
                }
            } else if !corrects_contract_plasma(&transaction.block, true_block) {
                return Err(ChainError::BlockAlreadyInPool);
            }
        }
        Self::check_fork_point_locked(state, address, previous)?;
        if !is_same_identifier && !force_add {
            // Competitor is the pool block at the first height the incoming block occupies
            // (Batch.head vs Batch.first fork-point priority).
            if let Some(competitor) = frontier.by_height(previous.height.wrapping_add(1))? {
                let replaced = Self::lookup_account_manager_locked(state, address)
                    .and_then(|mgr| mgr.layers.iter().find(|layer| layer.previous == previous))
                    .and_then(|layer| frontier.by_height(layer.identifier.height).transpose())
                    .transpose()?;
                if !is_user && replaced.is_some_and(|b| b.changes_hash != Hash::ZERO) {
                    return Err(ChainError::EmbeddedBlockImmutable);
                }
                Self::higher_priority_with_dp(
                    state.dynamic_plasma,
                    &transaction.block,
                    &competitor,
                )?;
            }
        }

        // The expiry clock restarts when another block becomes the account's oldest one, unless
        // that block does not pay the current price: equally underpriced blocks with ever
        // smaller hashes could otherwise hold the account's place forever.
        let restarts_clock = !is_same_identifier
            && (force_add
                || transaction.block.base_plasma == 0
                || state
                    .dynamic_plasma
                    .is_none_or(|plasma| plasma.valid_price(&transaction.block)));

        let manager = self.get_account_manager_locked(state, address)?;
        let is_oldest = previous == manager.stable_id;

        // A same-identifier replacement leaves the hash later uncommitted blocks chain onto
        // unchanged: collect them top down with deep-copied patches, then re-add bottom up.
        let mut progress = progress;
        let mut keep: Vec<(AccountBlockTransaction, LayerProgress)> = Vec::new();
        if is_same_identifier {
            if let Some(layer) = manager.layers.iter().find(|l| l.identifier == identifier) {
                progress = LayerProgress {
                    admitted_at: match layer.progress.admitted_at {
                        0 => admitted_at,
                        kept => kept,
                    },
                    ..progress
                };
            }
            if !force_add && transaction.changes.is_none() {
                // Only the plasma fields differ, so the state changes still hold.
                transaction.changes = manager.get_state_changes(identifier);
            }
            keep = later_transactions(manager, &frontier, identifier)?;
        }

        // Roll back batches atomically until the frontier equals `previous`, then insert.
        loop {
            let current_identifier = manager.frontier_identifier();
            if current_identifier == previous {
                break;
            }
            manager.pop().map_err(|err| {
                ChainError::FailedToAddAccountBlockTransaction(format!(
                    "can't pop manager; reason:{err}; frontier-identifier:{current_identifier:?}; identifier:{identifier:?}"
                ))
            })?;
        }

        manager.push(&mut transaction, progress)?;
        if is_oldest && restarts_clock {
            manager.head_since = admitted_at;
        }

        for (mut later, progress) in keep {
            if let Err(err) = manager.push(&mut later, progress) {
                zwarn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    header = ?later.block.header(),
                    "dropping later pending account-blocks after replacement"
                );
                break;
            }
        }
        Ok(())
    }

    fn refresh_acknowledgement_locked(&self, state: &mut PoolState) {
        state.acknowledgement = None;
        state.acknowledgement_err = None;
        let Some(ref cache_at) = state.cache_at else {
            return;
        };
        if let Some(ref si) = state.spork_index {
            if !si.is_frontier_active(BIT_DYNAMIC_PLASMA) {
                return;
            }
            let Some(frontier) = self.stable.get_frontier_momentum_store() else {
                return;
            };
            let parent_id = match frontier.identifier() {
                Ok(id) => id,
                Err(err) => {
                    zwarn!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        reason = %err,
                        "refusing user account-blocks: the momentum-acknowledged recency rule cannot be read"
                    );
                    state.acknowledgement_err = Some(Arc::new(err));
                    return;
                }
            };
            let frontier = Arc::new(frontier);
            match AcknowledgementRequirement::from_spork_index(
                parent_id,
                si,
                Box::new(move |h| frontier.get_momentum_by_height(h)),
                Some(Arc::clone(cache_at)),
                &self.params,
            ) {
                Ok(requirement) => {
                    state.acknowledgement = requirement;
                }
                Err(err) => {
                    zwarn!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        reason = %err,
                        "refusing user account-blocks: the momentum-acknowledged recency rule cannot be read"
                    );
                    state.acknowledgement_err = Some(Arc::new(err));
                }
            }
            return;
        }

        let Some(frontier) = self.stable.get_frontier_momentum_store() else {
            return;
        };
        match AcknowledgementRequirement::new(
            Some(frontier),
            Some(Arc::clone(cache_at)),
            &self.params,
        ) {
            Ok(requirement) => {
                state.acknowledgement = requirement;
            }
            Err(err) => {
                zwarn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "refusing user account-blocks: the momentum-acknowledged recency rule cannot be read"
                );
                state.acknowledgement_err = Some(Arc::new(err));
            }
        }
    }

    fn evict_failing_acknowledgements_locked(&self, state: &mut PoolState) {
        let Some(mut requirement) = state.acknowledgement.take() else {
            return;
        };
        let addresses: Vec<Address> = state.managers.keys().copied().collect();
        for address in addresses {
            if is_embedded_address(address) {
                continue;
            }
            let Some(manager) = state.managers.get_mut(&address) else {
                continue;
            };
            let mut cutoff = 0u64;
            let mut reason: Option<ChainError> = None;
            for (&height, block) in &manager.blocks {
                if let Err(err) = requirement.check(block) {
                    if !is_acknowledgement_rejection(&err) {
                        zwarn!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            block = ?block.header(),
                            reason = %err,
                            "keeping block whose momentum-acknowledged can't be checked"
                        );
                        continue;
                    }
                    if cutoff == 0 || height < cutoff {
                        cutoff = height;
                        reason = Some(err);
                    }
                }
            }
            if cutoff == 0 {
                continue;
            }
            zinfo!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                cutoff_height = cutoff,
                reason = ?reason,
                "evicting stale momentum-acknowledged suffix"
            );
            let mut drop_manager = false;
            loop {
                let frontier = manager.frontier_identifier();
                if frontier.height < cutoff {
                    break;
                }
                if let Err(err) = manager.pop() {
                    zerror!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        address = %address,
                        frontier = ?frontier,
                        reason = %err,
                        "failed to pop stale momentum-acknowledged block"
                    );
                    drop_manager = true;
                    break;
                }
            }
            if drop_manager || manager.blocks.is_empty() {
                state.detach_manager(address);
            }
        }
        state.acknowledgement = Some(requirement);
    }

    pub(crate) fn rebuild_locked(
        &self,
        state: &mut PoolState,
        detailed: &DetailedMomentum,
    ) -> Result<(), ChainError> {
        let addresses: Vec<Address> = state.managers.keys().copied().collect();
        zdebug!(
            target: targets::CHAIN,
            module = "account-pool",
            momentum_identifier = ?detailed.momentum.identifier(),
            "started rebuilding account-pool"
        );

        let mut first_err: Option<ChainError> = None;
        for address in addresses {
            zdebug!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                "start rebuilding"
            );
            let Some(mut old_manager) = state.detach_manager(address) else {
                continue;
            };
            let new_stable = self.stable.get_stable_account_kv(address);
            let new_stable_height = match read_frontier_identifier(&*new_stable) {
                Ok(id) => id.height,
                Err(err) => {
                    zerror!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        address = %address,
                        reason = %err,
                        "rebuild failed reading stable frontier, dropping pending blocks for address"
                    );
                    if first_err.is_none() {
                        first_err = Some(ChainError::Other(format!(
                            "account pool rebuild error. Unable to rebase address {address}. Reason {err}"
                        )));
                    }
                    continue;
                }
            };
            let old_frontier_height = old_manager.frontier_identifier().height;

            if new_stable_height >= old_frontier_height {
                zdebug!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    "no uncommitted changes"
                );
                continue;
            }

            let old_batches = old_manager.layers.len();
            if let Err(err) = old_manager.rebase(new_stable) {
                // A momentum confirmed another block than the pool had.
                zwarn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    reason = %err,
                    "rebuild failed, dropping pending blocks for address"
                );
                if first_err.is_none() {
                    first_err = Some(ChainError::Other(format!(
                        "account pool rebuild error. Unable to rebase address {address}. Reason {err}"
                    )));
                }
                continue;
            }

            if old_manager.layers.len() < old_batches {
                // Part of the chain was confirmed: the account is making progress.
                old_manager.head_since = detailed.momentum.height;
            }

            let mut invalid_from = 0u64;
            let heights: Vec<u64> = old_manager.blocks.keys().copied().collect();
            for height in heights {
                if height <= new_stable_height {
                    old_manager.blocks.remove(&height);
                    continue;
                }
                if let Some(block) = old_manager.blocks.get(&height) {
                    if block.momentum_acknowledged.height > detailed.momentum.height {
                        zinfo!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            address = %address,
                            block = ?block.header(),
                            ma_height = block.momentum_acknowledged.height,
                            frontier_height = detailed.momentum.height,
                            "dropping block with momentum-acknowledged above frontier"
                        );
                        if invalid_from == 0 || height < invalid_from {
                            invalid_from = height;
                        }
                    }
                }
            }
            if invalid_from != 0 {
                let mut pop_failed = false;
                loop {
                    let frontier = old_manager.frontier_identifier();
                    if frontier.height < invalid_from {
                        break;
                    }
                    if let Err(err) = old_manager.pop() {
                        zerror!(
                            target: targets::CHAIN,
                            module = "account-pool",
                            address = %address,
                            frontier = ?frontier,
                            invalid_from = invalid_from,
                            reason = %err,
                            "failed to pop invalid-MA suffix from account manager"
                        );
                        if first_err.is_none() {
                            first_err = Some(ChainError::Other(format!(
                                "account pool rebuild error. Unable to pop invalid-MA suffix for address {address}. Reason {err}"
                            )));
                        }
                        pop_failed = true;
                        break;
                    }
                }
                if pop_failed {
                    continue;
                }
                old_manager
                    .blocks
                    .retain(|&height, _| height < invalid_from);
            }

            if old_manager.blocks.is_empty() {
                zdebug!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    "rebuild produced no blocks, dropping manager"
                );
                continue;
            }

            let num_uncommitted = old_manager.blocks.len();
            old_manager.generation = old_manager.generation.wrapping_add(1);
            state.attach_manager(address, old_manager);
            zdebug!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                num_uncommitted = num_uncommitted,
                "successfully rebuild"
            );
        }

        self.sync_uncommitted_count(state);
        zdebug!(
            target: targets::CHAIN,
            module = "account-pool",
            "finished rebuilding account-pool"
        );
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    // ------------------------------------------------------------------------
    // Reorg window
    // ------------------------------------------------------------------------

    fn committed_frontier(&self) -> Option<HashHeight> {
        self.stable.get_frontier_momentum_store()?.identifier().ok()
    }

    /// Opens a reorg window unless one is open: from here on no block is admitted, and what is
    /// pending now is what [`Self::end_reorg_window`] starts from.
    pub(crate) fn begin_reorg_window(&self) {
        let mut state = self.ap_mu.lock();
        if state.window.is_some() || self.fence.halted().is_some() {
            return;
        }
        let managers = state
            .managers
            .iter()
            .map(|(&address, manager)| (address, manager.clone_manager()))
            .collect();
        state.window = Some(ReorgWindow {
            frontier: self.committed_frontier(),
            managers,
            first_listed: PeerHashMap::default(),
        });
        self.fence.open_window();
    }

    /// Closes the open reorg window, if there is one (`AccountPool.EndReorgWindow`).
    ///
    /// What happened to the pool in between does not count. If the chain is back where it was,
    /// so is the pool; otherwise the blocks that were pending before the reorg stay pending as
    /// far as they are valid on the chain as it is now.
    pub(crate) fn end_reorg_window(&self) {
        if !self.fence.is_window_open() {
            return;
        }
        // Declared before the pool lock is taken, so that it runs after its release.
        let _halt = HaltOnPanic(self);
        if std::thread::panicking() {
            return;
        }
        let mut state = self.ap_mu.lock();
        let Some(window) = state.window.take() else {
            return;
        };
        state.managers.clear();
        state.order.clear();
        for (address, manager) in window.managers {
            state.attach_manager(address, manager);
        }
        let frontier = self.committed_frontier();
        if frontier.is_none() || frontier != window.frontier {
            self.refresh_acknowledgement_locked(&mut state);
            self.prune_after_rollback_locked(&mut state);
        }
        self.sync_uncommitted_count(&state);
        if let Some(frontier) = frontier {
            self.evict_expired_user_accounts_locked(&mut state, frontier.height);
        }
        self.fence.close_window();
    }

    /// Refuses every block from now on, because the chain could not be brought back to a known
    /// state (`AccountPool.FailReorgWindow`). Only the first cause is kept, and readers go on
    /// seeing the pool as during the reorg.
    pub(crate) fn halt_admissions(&self, cause: impl std::fmt::Display) {
        zerror!(
            target: targets::CHAIN,
            module = "account-pool",
            reason = %cause,
            "chain state unknown, refusing momentums and account-blocks from now on"
        );
        let _state = self.ap_mu.lock();
        self.fence.halt(cause.to_string());
    }

    pub(crate) fn fence(&self) -> &AdmissionFence {
        &self.fence
    }

    /// Reports whether a momentum reorg is running (`AccountPool.ReorgWindowOpen`).
    pub fn reorg_window_open(&self) -> bool {
        self.fence.is_window_open()
    }

    /// The error every admission gets since a reorg failed for good, if one did
    /// (`AccountPool.AdmissionHaltedError`).
    pub fn admission_halted_error(&self) -> Option<ChainError> {
        self.fence.halted().map(ChainError::AdmissionHalted)
    }

    /// Admissions currently waiting for a reorg to end (`AccountPool.AdmissionsWaitingOnReorg`).
    pub fn admissions_waiting_on_reorg(&self) -> usize {
        self.fence.waiting()
    }

    /// Reports whether no reorg began since `ticket` was issued, so that a verdict reached under
    /// it stands (`AccountPool.ValidateAdmissionTicket`).
    pub fn validate_admission_ticket(&self, ticket: AdmissionTicket) -> Result<(), ChainError> {
        self.fence.validate(Some(ticket))
    }

    /// Returns a ticket to check a block under, waiting for a running reorg as `policy` allows
    /// (`AccountPool.AwaitAdmissionTicketWith`). The caller must hold no lock, and must read the
    /// chain only after this returned.
    pub fn await_admission_ticket(
        &self,
        policy: AdmissionWaitPolicy<'_>,
    ) -> Result<AdmissionTicket, ChainError> {
        self.fence.await_ticket(&policy.into())
    }

    /// Drops what is no longer valid on the committed chain as it is now
    /// (`AccountPool.planPruneAfterRollbackLocked`). See [`Self::prune_manager`].
    fn prune_after_rollback_locked(&self, state: &mut PoolState) {
        state.prune_again = false;
        if state.managers.is_empty() {
            return;
        }
        let Some((store, frontier)) = self
            .stable
            .get_frontier_momentum_store()
            .and_then(|store| store.identifier().ok().map(|id| (store, id)))
        else {
            state.prune_again = true;
            return;
        };

        let mut requirement = state.acknowledgement.take();
        let mut complete = state.acknowledgement_err.is_none();
        let addresses: Vec<Address> = state.managers.keys().copied().collect();
        for address in addresses {
            let Some(manager) = state.detach_manager(address) else {
                continue;
            };
            let before = manager.layers.len();
            let kept = if frontier.height == 0 {
                None
            } else {
                self.prune_manager(
                    &store,
                    frontier.height,
                    requirement.as_mut(),
                    address,
                    manager,
                    &mut complete,
                )
            };
            let after = kept.as_ref().map_or(0, |manager| manager.layers.len());
            if after < before {
                zinfo!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    num_dropped = before - after,
                    num_kept = after,
                    "dropped pending account-blocks after a momentum rollback"
                );
            }
            if let Some(manager) = kept {
                state.attach_manager(address, manager);
            }
        }
        state.acknowledgement = requirement;
        state.prune_again = !complete;
        self.sync_uncommitted_count(state);
    }

    /// Returns what is left of `manager`: without the batches that are confirmed by now, nothing
    /// if the next one does not link to the confirmed chain, and otherwise everything up to the
    /// first batch that became invalid. Clears `complete` if a read failed; the batch in question
    /// is kept.
    fn prune_manager<S: KvRead>(
        &self,
        store: &MomentumStore<S>,
        frontier_height: u64,
        mut requirement: Option<&mut AcknowledgementRequirement>,
        address: Address,
        mut manager: AccountManager,
        complete: &mut bool,
    ) -> Option<AccountManager> {
        let stable = self.stable.get_stable_account_kv(address);
        let Ok(confirmed) = read_frontier_identifier(&*stable) else {
            *complete = false;
            return Some(manager);
        };
        let start = manager
            .layers
            .iter()
            .take_while(|layer| layer.identifier.height <= confirmed.height)
            .count();
        if manager.layers.get(start)?.previous != confirmed {
            return None;
        }

        let mut end = start;
        for layer in &manager.layers[start..] {
            let block = manager.blocks.get(&layer.identifier.height)?;
            match is_invalid_on(store, requirement.as_deref_mut(), block) {
                Ok(true) => break,
                Ok(false) => {}
                Err(err) => {
                    *complete = false;
                    zwarn!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        block = ?block.header(),
                        reason = %err,
                        "keeping pending account-block that can't be checked after a momentum rollback"
                    );
                }
            }
            end += 1;
        }
        if end == start {
            return None;
        }
        manager.retain_batches(start..end, stable, confirmed);
        if start > 0 && !is_embedded_address(address) {
            // Part of the chain was confirmed: the account made progress then.
            let confirmed_at = store.get_block_confirmation_height(confirmed.hash);
            *complete &= confirmed_at.is_ok();
            manager.head_since = confirmed_at
                .ok()
                .filter(|&height| height > 0)
                .unwrap_or(frontier_height);
        }
        Some(manager)
    }

    /// Takes out everything that may rest on a momentum that was just removed, so that nothing
    /// does while a reorg goes on. This may drop too much; [`Self::end_reorg_window`] decides
    /// what stays.
    pub(crate) fn delete_momentum_opt(&self, detailed: Option<&DetailedMomentum>) {
        let spork_index = self.ap_mu.lock().spork_index.clone();
        let plasma = self.compute_dynamic_plasma_with(spork_index.as_deref());

        let mut state = self.ap_mu.lock();
        state.dynamic_plasma = plasma;

        if let Some(detailed) = detailed {
            if !state.managers.is_empty() {
                let mut touched: PeerHashSet<Address> = PeerHashSet::default();
                let mut rolled_back_sends: PeerHashSet<Hash> = PeerHashSet::default();
                for block in &detailed.account_blocks {
                    touched.insert(block.address);
                    if block.is_send_block() {
                        rolled_back_sends.insert(block.hash);
                    }
                }
                for address in touched {
                    state.detach_manager(address);
                }

                if !rolled_back_sends.is_empty() {
                    let orphaned: Vec<Address> = state
                        .managers
                        .iter()
                        .filter_map(|(&address, manager)| {
                            let has_orphan = manager.blocks.values().any(|block| {
                                block.is_receive_block()
                                    && block.block_type != BLOCK_TYPE_GENESIS_RECEIVE
                                    && rolled_back_sends.contains(&block.from_block_hash)
                            });
                            has_orphan.then_some(address)
                        })
                        .collect();
                    for address in orphaned {
                        state.detach_manager(address);
                    }
                }

                let popped_height = detailed.momentum.height;
                let addresses: Vec<Address> = state.managers.keys().copied().collect();
                for address in addresses {
                    let Some(manager) = state.managers.get_mut(&address) else {
                        continue;
                    };
                    let mut cutoff = 0u64;
                    for (&height, block) in &manager.blocks {
                        if block.momentum_acknowledged.height > 0
                            && block.momentum_acknowledged.height >= popped_height
                            && (cutoff == 0 || height < cutoff)
                        {
                            cutoff = height;
                        }
                    }
                    if cutoff == 0 {
                        continue;
                    }
                    zinfo!(
                        target: targets::CHAIN,
                        module = "account-pool",
                        address = %address,
                        cutoff_height = cutoff,
                        popped_height = popped_height,
                        "truncating stale momentum-acknowledged suffix"
                    );
                    let mut drop_manager = false;
                    loop {
                        let frontier = manager.frontier_identifier();
                        if frontier.height < cutoff {
                            break;
                        }
                        if let Err(err) = manager.pop() {
                            zerror!(
                                target: targets::CHAIN,
                                module = "account-pool",
                                address = %address,
                                frontier = ?frontier,
                                reason = %err,
                                "failed to pop stale block during truncation"
                            );
                            drop_manager = true;
                            break;
                        }
                    }
                    if drop_manager || manager.blocks.is_empty() {
                        state.detach_manager(address);
                    }
                }
                self.sync_uncommitted_count(&state);
            }
        }

        // Always refresh acknowledgement on exit (Go `defer ap.refreshAcknowledgement()`).
        self.refresh_acknowledgement_locked(&mut state);
    }

    /// Pre-Dynamic-Plasma content selector respecting `params.max_account_blocks_in_momentum`
    /// and [`MAX_DETAILED_MOMENTUM_WIRE_SIZE`] (`ap.filterBlocksToCommit`).
    pub fn filter_blocks_to_commit(&self, blocks: &[AccountBlock]) -> Vec<AccountBlock> {
        let max_blocks = self.params.max_account_blocks_in_momentum;
        let mut to_commit = Vec::with_capacity(blocks.len());
        let mut batch: Vec<&AccountBlock> = Vec::with_capacity(max_blocks);
        let header_size = worst_case_momentum_header_size();
        let mut size_estimate = header_size;
        let mut skipped_addresses: PeerHashSet<Address> = PeerHashSet::default();

        for block in blocks {
            if skipped_addresses.contains(&block.address) {
                continue;
            }
            batch.push(block);
            if block.block_type == BLOCK_TYPE_CONTRACT_SEND {
                continue;
            }
            if to_commit.len() + batch.len() > max_blocks {
                break;
            }

            let raw_size = batch_raw_size(&batch);
            if header_size.saturating_add(raw_size) > MAX_DETAILED_MOMENTUM_WIRE_SIZE {
                self.report_oversized_batch(&batch, raw_size, header_size, false, false);
                for skipped in batch.drain(..) {
                    skipped_addresses.insert(skipped.address);
                }
                continue;
            }

            let mut batch_size = 0usize;
            let mut unencodable = false;
            for b in &batch {
                match (block_wire_size(b), content_entry_size(b)) {
                    (Some(sz), Some(entry_sz)) => {
                        batch_size = batch_size.saturating_add(sz).saturating_add(entry_sz);
                    }
                    _ => {
                        unencodable = true;
                        break;
                    }
                }
            }
            if unencodable
                || size_estimate.saturating_add(batch_size) > MAX_DETAILED_MOMENTUM_WIRE_SIZE
            {
                self.report_oversized_batch(&batch, batch_size, header_size, true, unencodable);
                for skipped in batch.drain(..) {
                    skipped_addresses.insert(skipped.address);
                }
                continue;
            }

            size_estimate += batch_size;
            for b in batch.drain(..) {
                to_commit.push(b.clone());
            }
        }
        to_commit
    }

    fn report_oversized_batch(
        &self,
        batch: &[&AccountBlock],
        size: usize,
        header_size: usize,
        exact: bool,
        unencodable: bool,
    ) {
        let room = MAX_DETAILED_MOMENTUM_WIRE_SIZE.saturating_sub(header_size);
        if !unencodable && size <= room {
            return;
        }
        let Some(block) = batch.last() else {
            return;
        };
        let msg = if unencodable {
            "skipping pending account-block that can't be encoded"
        } else {
            "skipping pending account-block over the momentum wire budget"
        };

        {
            let mut state = self.ap_mu.lock();
            if state.oversized_reported.peek(&block.hash).is_some() {
                return;
            }
            state.oversized_reported.put(block.hash, ());
            #[cfg(test)]
            if let Some(ref mut sink) = state.warning_sink {
                sink.push(msg.to_string());
            }
        }

        if unencodable {
            zwarn!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                "skipping pending account-block that can't be encoded"
            );
        } else if exact {
            zwarn!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                batch_size = size,
                budget = room,
                "skipping pending account-block over the momentum wire budget"
            );
        } else {
            zwarn!(
                target: targets::CHAIN,
                module = "account-pool",
                header = ?block.header(),
                batch_size_at_least = size,
                budget = room,
                "skipping pending account-block over the momentum wire budget"
            );
        }
        let _ = msg;
    }

    fn get_uncommitted_account_blocks_by_address_locked(
        &self,
        state: &PoolState,
        address: Address,
    ) -> Vec<AccountBlock> {
        let stable_height = || {
            self.get_stable_account_store(address)
                .identifier()
                .map_or(0, |id| id.height)
        };
        if let Some(ref window) = state.window {
            return window.listed(address, stable_height());
        }
        let Some(manager) = Self::lookup_account_manager_locked(state, address) else {
            return Vec::new();
        };
        let stable_height = stable_height();
        let frontier_height = manager.frontier_identifier().height;

        if frontier_height <= stable_height || !manager.blocks.contains_key(&frontier_height) {
            return Vec::new();
        }

        // Since `frontier_height > stable_height`, `stable_height < u64::MAX` so
        // `stable_height + 1` cannot overflow, and `first >= stable_height + 1 >= 1`.
        let mut first = frontier_height;
        while first > stable_height + 1 && manager.blocks.contains_key(&(first - 1)) {
            first -= 1;
        }

        let cap = usize::try_from(frontier_height - first + 1)
            .unwrap_or(manager.blocks.len())
            .min(manager.blocks.len());
        let mut blocks = Vec::with_capacity(cap);
        for height in first..=frontier_height {
            if let Some(block) = manager.blocks.get(&height) {
                blocks.push(block.copy());
            }
        }
        blocks
    }

    // ------------------------------------------------------------------------
    // Public AccountPool Operations
    // ------------------------------------------------------------------------

    /// Inserts an unconfirmed account-block transaction, accepting the parent momentum's prices
    /// as well ([`PriceGrace::ParentMomentum`]).
    ///
    /// Gossip and this node's own blocks both come through here, and gossip needs the grace.
    pub fn add_account_block_transaction(
        &self,
        insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.add_account_block_transaction_with_grace(
            insert_guard,
            transaction,
            PriceGrace::ParentMomentum,
        )
    }

    /// Inserts an unconfirmed account-block transaction under every pool rule
    /// (`AccountPool.AddAccountBlockTransactionWithGrace`). `grace` applies only when the block
    /// extends its account's chain; a competing block is always priced at the frontier.
    ///
    /// An identical pending block is reported as [`ChainError::BlockAlreadyInPool`].
    pub fn add_account_block_transaction_with_grace(
        &self,
        _insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
        grace: PriceGrace,
    ) -> Result<(), ChainError> {
        let mut state = self.ap_mu.lock();
        self.add_account_block_transaction_locked(
            &mut state,
            transaction,
            Admission::Checked {
                grace,
                ticket: None,
            },
        )
    }

    /// Like [`Self::add_account_block_transaction_with_grace`], but refuses the block if a reorg
    /// began after `ticket` was issued (`AccountPool.AddAccountBlockTransactionWithTicket`).
    pub fn add_account_block_transaction_with_ticket(
        &self,
        _insert_guard: &InsertGuard<'_>,
        ticket: AdmissionTicket,
        transaction: AccountBlockTransaction,
        grace: PriceGrace,
    ) -> Result<(), ChainError> {
        let mut state = self.ap_mu.lock();
        self.add_account_block_transaction_locked(
            &mut state,
            transaction,
            Admission::Checked {
                grace,
                ticket: Some(ticket),
            },
        )
    }

    /// Inserts a block of a momentum being applied. No pool rule can refuse it; only a block that
    /// does not link to its account's chain is refused. An identical pending block is a no-op, and
    /// one with the same identifier but other bytes is replaced without losing later blocks.
    pub fn force_add_account_block_transaction(
        &self,
        _insert_guard: &InsertGuard<'_>,
        transaction: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        let mut state = self.ap_mu.lock();
        self.add_account_block_transaction_locked(&mut state, transaction, Admission::Forced)
    }

    /// Returns an independent copy of the stored uncommitted [`Patch`] for `(address, identifier)`,
    /// or `None` if absent (`0` DB opens, `0` manager allocations on miss).
    pub fn get_patch(&self, address: Address, identifier: HashHeight) -> Option<Patch> {
        if self.uncommitted_count.load(Ordering::Acquire) == 0 {
            return None;
        }
        let state = self.ap_mu.lock();
        Self::lookup_account_manager_locked(&state, address)?.get_patch(identifier)
    }

    /// Returns a point-in-time [`PoolAccountStore`] at `(address, identifier)`, or `None` if
    /// older than confirmed state or unknown (`RS-02`: `0` manager allocations on miss).
    pub fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<PoolAccountStore> {
        let state = self.ap_mu.lock();

        let stable = self.get_stable_account_store(address);
        let stable_identifier = match stable.identifier() {
            Ok(id) => id,
            Err(err) => {
                zwarn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    reason = %err,
                    "unable to read stable account identifier"
                );
                return None;
            }
        };
        if stable_identifier == identifier {
            return Some(stable);
        } else if stable_identifier.height > identifier.height {
            zinfo!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                stable_identifier = ?stable_identifier,
                reason = "older than most stable account",
                "unable to get account store"
            );
            return None;
        }

        let Some(manager) = Self::lookup_account_manager_locked(&state, address) else {
            zinfo!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                frontier_identifier = ?stable_identifier,
                reason = "missing-db",
                "unable to get account store"
            );
            return None;
        };
        let Some(view) = manager.get_view(identifier) else {
            let frontier = manager.frontier_identifier();
            zinfo!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                frontier_identifier = ?frontier,
                reason = "missing-db",
                "unable to get account store"
            );
            return None;
        };
        Some(AccountStore::new(address, view))
    }

    /// Returns the frontier [`PoolAccountStore`] for `address` (lock-free [`StableAccountView`]
    /// when `uncommitted_count == 0`, or pooled overlay view when pending blocks exist).
    pub fn get_frontier_account_store(&self, address: Address) -> PoolAccountStore {
        if self.uncommitted_count.load(Ordering::Acquire) == 0 {
            return self.get_stable_account_store(address);
        }
        let state = self.ap_mu.lock();
        self.get_frontier_account_store_locked(&state, address)
    }

    /// Returns the filtered list of uncommitted blocks eligible for the next momentum.
    pub fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
        if self.uncommitted_count.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let all = self.get_all_uncommitted_account_blocks();
        self.filter_blocks_to_commit(&all)
    }

    /// Returns all uncommitted account blocks across all pooled addresses; during a reorg those
    /// from before it that no momentum of the new chain settled.
    pub fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        let state = self.ap_mu.lock();
        let managers = match state.window {
            Some(ref window) => &window.managers,
            None => &state.managers,
        };
        let addresses: Vec<Address> = managers.keys().copied().collect();
        let mut blocks = Vec::new();
        for address in addresses {
            blocks.extend(self.get_uncommitted_account_blocks_by_address_locked(&state, address));
        }
        blocks
    }

    /// Returns uncommitted account blocks buffered for `address` in ascending height order; during
    /// a reorg like [`Self::get_all_uncommitted_account_blocks`].
    pub fn get_uncommitted_account_blocks_by_address(&self, address: Address) -> Vec<AccountBlock> {
        let state = self.ap_mu.lock();
        self.get_uncommitted_account_blocks_by_address_locked(&state, address)
    }

    /// Reports whether any account has a pending block.
    #[inline]
    pub fn has_any_uncommitted(&self) -> bool {
        self.uncommitted_count() > 0
    }

    /// Reports whether any user (non-embedded) account has a pending block.
    pub fn has_any_uncommitted_user_blocks(&self) -> bool {
        self.has_any_uncommitted() && !self.ap_mu.lock().order.is_empty()
    }

    /// Reports whether `address` has a pending block.
    pub fn has_uncommitted_blocks(&self, address: Address) -> bool {
        self.batch_count(address) > 0
    }

    /// Reports whether the batch headed by `identifier` is pending for `address`
    /// (`AccountPool.HasUncommittedBlock`); a descendant inside a batch does not count.
    pub fn has_uncommitted_block(&self, address: Address, identifier: HashHeight) -> bool {
        self.has_any_uncommitted()
            && self.ap_mu.lock().managers.get(&address).is_some_and(|m| {
                m.layers
                    .binary_search_by_key(&identifier.height, |layer| layer.identifier.height)
                    .is_ok_and(|i| m.layers[i].identifier == identifier)
            })
    }

    /// Accounts with pending blocks, in ascending address order.
    pub fn get_all_uncommitted_addresses(&self) -> Vec<Address> {
        let mut addresses: Vec<Address> = self.ap_mu.lock().managers.keys().copied().collect();
        addresses.sort_unstable();
        addresses
    }

    /// User accounts with pending blocks, in ascending address order.
    pub fn get_all_uncommitted_user_addresses(&self) -> Vec<Address> {
        let mut addresses: Vec<Address> = self.ap_mu.lock().order.values().copied().collect();
        addresses.sort_unstable();
        addresses
    }

    /// The first `max_blocks` pending blocks of the user account `address`, oldest first; empty
    /// for an embedded contract (`AccountPool.SnapshotUncommittedUserBlocks`).
    pub fn snapshot_uncommitted_user_blocks(
        &self,
        address: Address,
        max_blocks: usize,
    ) -> Vec<UncommittedBlockMeta> {
        if is_embedded_address(address) || !self.has_any_uncommitted() {
            return Vec::new();
        }
        let state = self.ap_mu.lock();
        let Some(manager) = state.managers.get(&address) else {
            return Vec::new();
        };
        manager
            .layers
            .iter()
            .take(max_blocks)
            .filter_map(|layer| {
                let block = manager.blocks.get(&layer.identifier.height)?;
                Some(UncommittedBlockMeta {
                    block: block.copy(),
                    admitted_at_height: layer.progress.admitted_at,
                })
            })
            .collect()
    }

    /// Describes the oldest pending block of the user account `address`; `None` for an embedded
    /// contract (`AccountPool.PeekUncommittedUserHead`).
    pub fn peek_uncommitted_user_head(&self, address: Address) -> Option<UncommittedHeadPeek> {
        if is_embedded_address(address) || !self.has_any_uncommitted() {
            return None;
        }
        let state = self.ap_mu.lock();
        let manager = state.managers.get(&address)?;
        let layer = manager.layers.first()?;
        let block = manager.blocks.get(&layer.identifier.height)?;
        Some(UncommittedHeadPeek {
            address,
            hash: block.hash,
            height: block.height,
            momentum_acknowledged: block.momentum_acknowledged,
            fused_plasma: block.fused_plasma,
            difficulty: block.difficulty,
            base_plasma: block.base_plasma,
            admitted_at_height: layer.progress.admitted_at,
            rebroadcast_last_sent: layer.progress.rebroadcast_last_sent,
            rebroadcast_attempts: layer.progress.rebroadcast_attempts,
        })
    }

    /// Records that the oldest pending blocks `heads` were sent again at momentum height
    /// `sent_at_height`, counting at most `max_attempts` per block
    /// (`AccountPool.RecordUncommittedHeadRebroadcasts`). A block that is no longer its account's
    /// oldest one is skipped, and the record goes away with the block.
    pub fn record_uncommitted_head_rebroadcasts(
        &self,
        heads: &[UncommittedHeadRef],
        sent_at_height: u64,
        max_attempts: u8,
    ) {
        if heads.is_empty() {
            return;
        }
        let mut state = self.ap_mu.lock();
        for head in heads {
            if is_embedded_address(head.address) {
                continue;
            }
            let Some(layer) = state
                .managers
                .get_mut(&head.address)
                .and_then(|manager| manager.layers.first_mut())
            else {
                continue;
            };
            if layer.identifier.hash != head.hash {
                continue;
            }
            layer.progress.rebroadcast_last_sent = sent_at_height;
            if layer.progress.rebroadcast_attempts < max_attempts {
                layer.progress.rebroadcast_attempts += 1;
            }
        }
    }

    /// Captures an independent snapshot of `addresses` for rollback after a failed insertion.
    ///
    /// On the IBD fast-path (`managers.is_empty()`), performs zero `HashMap` allocations and
    /// zero `AccountManager` clones.
    pub fn snapshot_uncommitted(
        &self,
        _insert_guard: &InsertGuard<'_>,
        addresses: &[Address],
    ) -> UncommittedSnapshot {
        let state = self.ap_mu.lock();
        let during_reorg = state.window.is_some();
        if state.managers.is_empty() {
            return UncommittedSnapshot {
                kind: SnapshotKind::EmptyPool(addresses.to_vec()),
                during_reorg,
            };
        }
        let mut managers =
            PeerHashMap::with_capacity_and_hasher(addresses.len(), Default::default());
        for &address in addresses {
            if managers.contains_key(&address) {
                continue;
            }
            match state.managers.get(&address) {
                None => {
                    managers.insert(address, None);
                }
                Some(manager) => {
                    managers.insert(address, Some(manager.clone_manager()));
                }
            }
        }
        UncommittedSnapshot {
            kind: SnapshotKind::Captured(managers),
            during_reorg,
        }
    }

    /// Restores a previously captured [`UncommittedSnapshot`].
    ///
    /// During a reorg, one from before it also replaces what the end of the reorg starts from.
    pub fn restore_uncommitted(
        &self,
        _insert_guard: &InsertGuard<'_>,
        snapshot: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        let Some(snapshot) = snapshot else {
            return Ok(());
        };
        let mut state = self.ap_mu.lock();
        let accounts: Vec<(Address, Option<AccountManager>)> = match snapshot.kind {
            SnapshotKind::EmptyPool(addrs) => addrs.into_iter().map(|a| (a, None)).collect(),
            SnapshotKind::Captured(managers) => managers.into_iter().collect(),
        };
        for (address, manager) in accounts {
            if let Some(window) = state.window.as_mut().filter(|_| !snapshot.during_reorg) {
                window.first_listed.remove(&address);
                match manager {
                    Some(ref mgr) => window.managers.insert(address, mgr.clone_manager()),
                    None => window.managers.remove(&address),
                };
            }
            match manager {
                Some(mgr) => state.attach_manager(address, mgr),
                None => drop(state.detach_manager(address)),
            }
        }
        self.sync_uncommitted_count(&state);
        Ok(())
    }
}

/// Halts admission when dropped by a panic: neither the chain nor the pool is known to be whole
/// then.
struct HaltOnPanic<'a>(&'a AccountPool);

impl Drop for HaltOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.halt_admissions("panic inside momentum reorg window");
        }
    }
}

/// Convenience constructor mirroring Go `chain.NewAccountPool`.
pub fn new_account_pool(stable: Arc<dyn Stable>) -> Arc<AccountPool> {
    AccountPool::new(stable)
}

/// Convenience constructor with explicit [`ProtocolParams`].
pub fn new_account_pool_with_params(
    stable: Arc<dyn Stable>,
    params: Arc<ProtocolParams>,
) -> Arc<AccountPool> {
    AccountPool::with_params(stable, params)
}

/// Returns the identifier `block` (or its first descendant) must be appended to, after checking
/// that the descendants form one unbroken chain of the block's own account (`chain.blockLinkInfo`).
fn check_block_links(block: &AccountBlock) -> Result<HashHeight, ChainError> {
    let first = block.descendant_blocks.first().unwrap_or(block);
    if block.height == 0 || first.height == 0 {
        return Err(ChainError::InvalidBlockHeight);
    }
    if first.address != block.address {
        return Err(ChainError::AccountAddressMismatch);
    }
    let mut below = first;
    for next in block.descendant_blocks.iter().chain([block]).skip(1) {
        if below.height.checked_add(1) != Some(next.height) || next.previous_hash != below.hash {
            return Err(ChainError::AccountBlockGap);
        }
        if next.address != block.address {
            return Err(ChainError::AccountAddressMismatch);
        }
        below = next;
    }
    Ok(HashHeight::new(first.previous_hash, first.height - 1))
}

/// Reports whether `incoming` is the pending contract receive `pending` without its plasma
/// fields. Those must be zero but are not covered by the hash, so a peer can forge them; the
/// correct copy then has to take the forged one's place.
fn corrects_contract_plasma(incoming: &AccountBlock, pending: &AccountBlock) -> bool {
    is_embedded_address(incoming.address)
        && incoming.block_type == BLOCK_TYPE_CONTRACT_RECEIVE
        && pending.changes_hash == incoming.changes_hash
        && (pending.base_plasma != 0 || pending.total_plasma != 0)
        && incoming.base_plasma == 0
        && incoming.total_plasma == 0
}

/// Reports whether `block` can no longer be confirmed on the chain that ends with `store`: its
/// acknowledged momentum was replaced, the send it receives is not confirmed early enough or
/// was received already, or its acknowledgement is too old for a spork enforced by now.
fn is_invalid_on<S: KvRead>(
    store: &MomentumStore<S>,
    requirement: Option<&mut AcknowledgementRequirement>,
    block: &AccountBlock,
) -> Result<bool, ChainError> {
    let acknowledged = block.momentum_acknowledged;
    if acknowledged != HashHeight::ZERO
        && store
            .get_momentum_by_height(acknowledged.height)?
            .is_none_or(|momentum| momentum.hash != acknowledged.hash)
    {
        return Ok(true);
    }
    if block.is_receive_block() && !block.from_block_hash.is_zero() {
        let sent_at = store.get_block_confirmation_height(block.from_block_hash)?;
        if sent_at == 0 || (acknowledged.height > 0 && sent_at > acknowledged.height) {
            return Ok(true);
        }
        if block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE
            && store
                .account_store(block.address)
                .is_received(block.from_block_hash)?
        {
            return Ok(true);
        }
    }
    if let Some(requirement) = requirement.filter(|_| !is_embedded_address(block.address)) {
        match requirement.check(block) {
            Err(err) if is_acknowledgement_rejection(&err) => return Ok(true),
            res => res?,
        }
    }
    Ok(false)
}

/// Copies every pending transaction above `identifier`, lowest first, for re-adding after the
/// block at `identifier` was exchanged.
fn later_transactions(
    manager: &AccountManager,
    frontier: &PoolAccountStore,
    identifier: HashHeight,
) -> Result<Vec<(AccountBlockTransaction, LayerProgress)>, ChainError> {
    let frontier_identifier = manager.frontier_identifier();
    let fail = |reason: &str| {
        ChainError::FailedToAddAccountBlockTransaction(format!(
            "reason:{reason}; frontier-identifier:{frontier_identifier:?}; identifier:{identifier:?}"
        ))
    };

    let mut keep = Vec::new();
    let mut height = frontier_identifier.height;
    while height > identifier.height {
        let later = frontier
            .by_height(height)
            .ok()
            .flatten()
            .ok_or_else(|| fail("can't read later pending block"))?;

        // Loop-termination guard BEFORE any patch read or allocation:
        // each block's previous must sit strictly below the block itself.
        if later.previous().height >= later.height {
            return Err(fail("non-descending previous height"));
        }

        let later_identifier = later.identifier();
        // Adding the block again adds its frontier entries again.
        let changes = manager
            .get_state_changes(later_identifier)
            .ok_or_else(|| fail("missing later pending patch"))?;
        let progress = manager
            .layers
            .iter()
            .find(|layer| layer.identifier == later_identifier)
            .map_or_else(LayerProgress::default, |layer| layer.progress);

        height = later.previous().height;
        keep.push((AccountBlockTransaction::new(later, changes), progress));
    }
    keep.reverse();
    Ok(keep)
}

/// Reports whether `a` should replace `b` under Dynamic Plasma pricing (`chain.higherPricedBlock`).
///
/// An exact price tie is resolved by strictly smallest hash (`a.hash < b.hash`).
pub fn higher_priced_block(
    plasma: DynamicPlasma,
    a: &AccountBlock,
    b: &AccountBlock,
) -> Result<(), ChainError> {
    match plasma.higher_price(a, b) {
        Ok(()) => Ok(()),
        Err(DpError::BlockPriceSame) => {
            if a.hash.bytes() >= b.hash.bytes() {
                Err(ChainError::ForkLostTieBreak)
            } else {
                Ok(())
            }
        }
        Err(DpError::BlockPriceWorse) => Err(ChainError::BlockPriceWorse),
    }
}

/// Cheap lower bound on the RLP-encoded size of `batch` (iterative, stack-safe).
fn batch_raw_size(batch: &[&AccountBlock]) -> usize {
    batch.iter().map(|b| block_raw_size(b)).sum()
}

fn block_raw_size(root: &AccountBlock) -> usize {
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(block) = stack.pop() {
        total = total
            .saturating_add(block.data.len())
            .saturating_add(block.public_key.len())
            .saturating_add(block.signature.len());
        for d in block.descendant_blocks.iter() {
            stack.push(d);
        }
    }
    total
}

/// RLP-encoded size of a fully populated momentum header with every field at maximum width.
pub(crate) fn worst_case_momentum_header_size() -> usize {
    let mut ff_hash = [0u8; 32];
    ff_hash[0] = 0xff;
    let m = Momentum {
        version: 2,
        chain_identifier: u64::MAX,
        hash: Hash(ff_hash),
        previous_hash: Hash(ff_hash),
        height: u64::MAX,
        timestamp_unix: u64::MAX,
        data: Vec::new(),
        content: MomentumContent::default(),
        changes_hash: Hash(ff_hash),
        public_key: vec![0u8; 32],
        signature: vec![0u8; 64],
        next_fusion_price: u64::MAX,
        next_work_price: u64::MAX,
        timestamp: None,
    };
    encode_momentum(&m).len()
}

/// Exact RLP-encoded size of `block` including descendants, or `None` on encoding failure.
pub(crate) fn block_wire_size(block: &AccountBlock) -> Option<usize> {
    account_block_rlp_length(block).ok()
}

/// Exact RLP-encoded size of the `AccountHeader` entry `block` contributes to `Momentum.content`.
pub(crate) fn content_entry_size(block: &AccountBlock) -> Option<usize> {
    Some(block.header().rlp_encoded_len())
}

impl MomentumEventListener for AccountPool {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        let spork_index = self.ap_mu.lock().spork_index.clone();
        let plasma = self.compute_dynamic_plasma_with(spork_index.as_deref());

        let mut state = self.ap_mu.lock();
        state.dynamic_plasma = plasma;
        if let Some(ref mut window) = state.window {
            window.confirm(&detailed.account_blocks);
        }

        // IBD fast-path: when zero uncommitted blocks exist, skip manager rebuild & eviction
        // while keeping DP and acknowledgement recency 100% observationally identical.
        if self.uncommitted_count.load(Ordering::Acquire) > 0 || !state.managers.is_empty() {
            if let Err(err) = self.rebuild_locked(&mut state, detailed) {
                // What went wrong at which address is logged there.
                zdebug!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    reason = %err,
                    "failed to handle InsertMomentum in AccountPool"
                );
            }
            self.refresh_acknowledgement_locked(&mut state);
            // Not in the middle of a reorg: what counts is the pool its end brings back.
            if state.prune_again && state.window.is_none() {
                self.prune_after_rollback_locked(&mut state);
            }
            self.evict_failing_acknowledgements_locked(&mut state);
            self.sync_uncommitted_count(&state);
            self.evict_expired_user_accounts_locked(&mut state, detailed.momentum.height);
        } else {
            self.refresh_acknowledgement_locked(&mut state);
        }
    }

    fn delete_momentum(&self, detailed: &DetailedMomentum) {
        self.delete_momentum_opt(Some(detailed));
    }
}

#[cfg(test)]
#[path = "account_pool_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "account_pool_liveness_tests.rs"]
mod liveness_tests;

#[cfg(test)]
#[path = "account_pool_reorg_tests.rs"]
mod reorg_tests;
