//! In-memory unconfirmed account-block pool layered over momentum-confirmed state
//! (`chain/account_pool.go`).
//!
//! v2 Architecture (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §4.3.5, §7.1):
//! - **Single `L4` mutex (`ap_mu: Mutex<PoolState>`)**: unifies `managers`, `dynamic_plasma`,
//!   `acknowledgement`, `acknowledgement_err`, `cache_at` and `spork_index` under ONE `L4` lock,
//!   eliminating the legacy `changes` vs `plasma` lock-order hazard.
//! - **C6 hash-flooding safety**: all address/hash maps use [`PeerHashMap`]/[`PeerHashSet`]
//!   (`RandomState` / SipHash-1-3).
//! - **Lock-free `uncommitted_count: AtomicUsize` IBD fast-path**: when `uncommitted_count == 0`,
//!   reads (`get_frontier_account_store`, `get_patch`) bypass `ap_mu`, `insert_momentum` skips
//!   manager rebuild/eviction, and `snapshot_uncommitted` skips `AccountManager` cloning while
//!   keeping DP, recency, and `StableAccountView` 100% observationally identical to the slow path.
//! - **`RS-02` [`StableAccountView`]**: read misses for addresses not in `managers` return a
//!   lightweight stable view directly without allocating or inserting a manager.
//! - **Atomic batch stack**: groups `ContractReceive` + `descendant_blocks` in one `PoolLayer` so
//!   `add`, `pop`, `rebase`, and replacement drop or preserve whole batches atomically with zero
//!   `Arc<dyn Db>` / `MergedDb` indirection.
//!
//! Admission, capacity and expiry follow go-zenon-v1 `internal/chain/account_pool.go`. They are
//! this node's policy, not consensus: the blocks of a momentum are executed on a
//! [`crate::MomentumOverlay`], which applies none of them, and neither does
//! [`AccountPool::force_add_account_block_transaction`].

use std::cmp::Ordering as CmpOrdering;
use std::collections::BTreeMap;
use std::ops::{Bound, Range};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use zenon_common::bytes::uint64_to_bytes;
use zenon_common::hash::{PeerHashMap, PeerHashSet};
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{prefix_end, KvError, KvIter, KvRead, PrefixedKv};
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{is_embedded_address, Address, Hash, HashHeight};
use zenon_common::{zdebug, zerror, zinfo, zwarn};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_GENESIS_RECEIVE,
};
use zenon_pow::dp::{min_base_plasma, DpError, DynamicPlasma};
use zenon_store::{
    entry_by_height_key, height_by_hash_key, Patch, ENTRY_BY_HEIGHT_PREFIX,
    FRONTIER_IDENTIFIER_KEY, HEIGHT_BY_HASH_PREFIX,
};

use crate::account::AccountStore;
use crate::acknowledgement_recency::{
    check_opt_requirement, AcknowledgementRequirement, CacheStoreAt,
};
use crate::admission_fence::{AdmissionFence, AdmissionTicket, AdmissionWaitPolicy};
use crate::error::{is_acknowledgement_rejection, ChainError, CANONICAL_STATE_UNCERTAIN};
use crate::indexes::{SporkIndex, BIT_DYNAMIC_PLASMA};
use crate::interface::{InsertGuard, MomentumEventListener};
use crate::momentum::{get_account_store_prefix, MomentumStore};
use crate::store::read_frontier_identifier;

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

/// Writes over a confirmed state; `None` for what they delete.
pub(crate) type OverlayMap = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

/// Does the writes of `patch` too.
pub(crate) fn put_patch(overlay: &mut OverlayMap, patch: &Patch) {
    for (key, value) in patch.iter() {
        overlay.insert(key.to_vec(), value.map(<[u8]>::to_vec));
    }
}

fn changes_of<'a>(patches: impl Iterator<Item = &'a Patch>) -> OverlayMap {
    let mut changes = OverlayMap::new();
    for patch in patches {
        put_patch(&mut changes, patch);
    }
    changes
}

/// Takes what executing the block changed, with the entries its account chain needs for it and
/// for its descendants: the frontier, and each block by hash and by height.
pub(crate) fn steal_patch(transaction: &mut AccountBlockTransaction) -> Result<Patch, ChainError> {
    let mut patch = transaction.steal_changes();
    for commit in transaction.blocks() {
        let id = commit.identifier();
        let data = commit.serialize()?;
        patch.put(FRONTIER_IDENTIFIER_KEY, &id.serialize());
        patch.put(&height_by_hash_key(id.hash), &uint64_to_bytes(id.height));
        patch.put(&entry_by_height_key(id.height), &data);
    }
    Ok(patch)
}

/// Refuses `block` unless it, or its first descendant, follows `frontier`.
pub(crate) fn check_follows(block: &AccountBlock, frontier: HashHeight) -> Result<(), ChainError> {
    if block.previous() == frontier {
        return Ok(());
    }
    Err(ChainError::Other(format!(
        "can't insert identifier {:?}. previous doesn't match with current frontier {frontier:?}",
        block.identifier()
    )))
}

/// Immutable point-in-time read view merging an uncommitted account overlay over its confirmed
/// stable base (2-level lookup, O(1) `Arc` clone, bidirectional `DoubleEndedIterator`).
#[derive(Clone)]
pub struct PooledAccountView {
    stable: Arc<dyn KvRead + Send + Sync>,
    overlay: Arc<OverlayMap>,
}

impl PooledAccountView {
    #[inline]
    pub(crate) fn new(stable: Arc<dyn KvRead + Send + Sync>, overlay: Arc<OverlayMap>) -> Self {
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

/// One pending batch: a block with its descendants. Pop, rebase and replacement drop or keep all
/// of it.
#[derive(Clone)]
pub(crate) struct PoolLayer {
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
    pub(crate) layers: Vec<PoolLayer>,
    /// What all of `layers` change together, put together when it is needed. Only this one state
    /// is kept: an account can have hundreds of blocks pending.
    pub(crate) state: OnceLock<Arc<OverlayMap>>,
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

/// How much is pending in one account or in the whole pool.
#[derive(Clone, Copy, Default)]
struct Counts {
    blocks: usize,
    /// A batch counts once however many descendants it has.
    batches: usize,
    /// Those of `blocks` that are not of an embedded contract.
    user_blocks: usize,
}

impl AccountManager {
    pub(crate) fn new(stable: Arc<dyn KvRead + Send + Sync>) -> Result<Self, ChainError> {
        let stable_id = read_frontier_identifier(&*stable)?;
        Ok(Self {
            stable,
            stable_id,
            layers: Vec::new(),
            state: OnceLock::new(),
            blocks: PeerHashMap::default(),
            head_since: 0,
            order_seq: 0,
            generation: 0,
            #[cfg(test)]
            hide_patches: false,
        })
    }

    /// What is pending here, for the manager of `address`.
    #[inline]
    fn counts(&self, address: Address) -> Counts {
        let blocks = self.blocks.len();
        Counts {
            blocks,
            batches: self.layers.len(),
            user_blocks: if is_embedded_address(address) {
                0
            } else {
                blocks
            },
        }
    }

    #[inline]
    pub(crate) fn frontier_identifier(&self) -> HashHeight {
        self.layers.last().map_or(self.stable_id, |l| l.identifier)
    }

    fn state(&self) -> &Arc<OverlayMap> {
        self.state
            .get_or_init(|| Arc::new(changes_of(self.layers.iter().map(|layer| &*layer.patch))))
    }

    pub(crate) fn frontier_view(&self) -> AccountKvView {
        let stable = Arc::clone(&self.stable);
        if self.layers.is_empty() {
            return AccountKvView::Stable(StableAccountView::new(stable));
        }
        AccountKvView::Pooled(PooledAccountView::new(stable, Arc::clone(self.state())))
    }

    /// The batches up to the one with the block `identifier`: none for the last confirmed block.
    pub(crate) fn layers_up_to(&self, identifier: HashHeight) -> Option<&[PoolLayer]> {
        let holds = |layer: &PoolLayer| {
            layer.identifier == identifier || layer.descendant_ids.contains(&identifier)
        };
        match self.layers.iter().rposition(holds) {
            Some(last) => Some(&self.layers[..=last]),
            None => (identifier == self.stable_id).then_some(&[]),
        }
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
        let previous = self.frontier_identifier();
        check_follows(&transaction.block, previous)?;
        let patch = steal_patch(transaction)?;
        let block = &transaction.block;
        let head = block.identifier();
        let descendants = block.descendant_blocks.iter();
        let descendant_ids = descendants.map(AccountBlock::identifier).collect();
        let heights = transaction.blocks().iter().map(|b| b.height).collect();

        // Copies the state only if somebody still reads the one before this block.
        let mut state = Arc::clone(self.state());
        self.state.take();
        put_patch(Arc::make_mut(&mut state), &patch);
        self.state = OnceLock::from(state);

        self.layers.push(PoolLayer {
            identifier: head,
            previous,
            descendant_ids,
            heights,
            patch: Arc::new(patch),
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

    /// Atomically pops the top batch (`ContractReceive` + all its descendants).
    pub(crate) fn pop(&mut self) -> Result<(), ChainError> {
        let Some(popped) = self.layers.pop() else {
            return Err(ChainError::Other("can't rollback stable db".into()));
        };
        self.state = OnceLock::new();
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
        self.layers.drain(..range.start);
        self.state = OnceLock::new();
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
            layers: self.layers.clone(),
            state: self.state.clone(),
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

    /// The batches of `address` that are still pending for readers.
    fn layers(&self, address: Address) -> &[PoolLayer] {
        let Some(manager) = self.managers.get(&address) else {
            return &[];
        };
        let first = self.first_listed.get(&address).copied().unwrap_or(0);
        &manager.layers[first..]
    }

    /// The pending blocks of `address` above `confirmed_height`, for readers.
    fn listed(&self, address: Address, confirmed_height: u64) -> Vec<AccountBlock> {
        let Some(manager) = self.managers.get(&address) else {
            return Vec::new();
        };
        self.layers(address)
            .iter()
            .flat_map(|layer| &layer.heights)
            .filter(|&&height| height > confirmed_height)
            .filter_map(|height| manager.blocks.get(height))
            .map(AccountBlock::copy)
            .collect()
    }
}

fn listed_batches(layers: &[PoolLayer]) -> Vec<ListedBatch> {
    let batches = layers.iter().map(|layer| ListedBatch {
        identifier: layer.identifier,
        previous: layer.previous,
        patch: Arc::clone(&layer.patch),
    });
    batches.collect()
}

/// What a reader takes from the pool, to put it on the confirmed state once the pool is no longer
/// locked.
struct ListedBatch {
    identifier: HashHeight,
    previous: HashHeight,
    patch: Arc<Patch>,
}

/// The confirmed state `stable` with what `batches` change on top of it, if they follow it.
fn view_with(
    stable: Arc<dyn KvRead + Send + Sync>,
    batches: &[ListedBatch],
) -> Result<AccountKvView, ChainError> {
    if batches.is_empty() {
        return Ok(AccountKvView::Stable(StableAccountView::new(stable)));
    }
    let confirmed = read_frontier_identifier(&*stable)?;
    Ok(match changes_on_top(confirmed, batches) {
        Some(changes) => AccountKvView::Pooled(PooledAccountView::new(stable, changes)),
        None => AccountKvView::Stable(StableAccountView::new(stable)),
    })
}

/// What `batches` change on top of the block `confirmed`, if they follow it.
fn changes_on_top(confirmed: HashHeight, batches: &[ListedBatch]) -> Option<Arc<OverlayMap>> {
    let mut pending = batches
        .iter()
        .skip_while(|batch| batch.identifier.height <= confirmed.height)
        .peekable();
    pending.peek().filter(|next| next.previous == confirmed)?;
    Some(Arc::new(changes_of(pending.map(|batch| &*batch.patch))))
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
    /// The committed frontier that `dynamic_plasma` and `parent_plasma` were read at.
    priced_at: HashHeight,
    pub(crate) dynamic_plasma: Option<DynamicPlasma>,
    /// Prices of the momentum before `priced_at`.
    parent_plasma: Option<DynamicPlasma>,
    pub(crate) cache_at: Option<CacheStoreAt>,
    pub(crate) spork_index: Option<Arc<SporkIndex>>,
    pub(crate) acknowledgement: Option<AcknowledgementRequirement>,
    pub(crate) acknowledgement_err: Option<Arc<ChainError>>,
}

/// What a user block has to pay on top of `frontier`. All of it is read from one view of the
/// chain: the price of a frontier next to that of another one's parent says nothing.
#[derive(Debug, Clone, Copy, Default)]
struct FloorPrices {
    frontier: HashHeight,
    /// `None` before `DynamicPlasmaSpork`, or if they can't be read.
    next: Option<DynamicPlasma>,
    /// Those of the momentum before `frontier`.
    parent: Option<DynamicPlasma>,
}

impl FloorPrices {
    /// Refuses a user block that pays less than the floor price: it could never be confirmed
    /// at the current price and would only block its account until it expires.
    fn check(&self, block: &AccountBlock, grace: PriceGrace) -> Result<(), ChainError> {
        let Some(next) = self.next else {
            return Ok(());
        };
        if block.base_plasma == 0 || next.valid_price(block) {
            return Ok(());
        }
        let parent = self.parent.filter(|_| grace == PriceGrace::ParentMomentum);
        if parent.is_some_and(|parent| parent.valid_price(block)) {
            return Ok(());
        }
        Err(ChainError::BlockPriceTooSmall)
    }
}

impl PoolState {
    /// Takes over the prices of a new frontier.
    fn set_prices(&mut self, prices: FloorPrices) {
        self.priced_at = prices.frontier;
        self.dynamic_plasma = prices.next;
        self.parent_plasma = prices.parent;
    }

    fn prices(&self) -> FloorPrices {
        FloorPrices {
            frontier: self.priced_at,
            next: self.dynamic_plasma,
            parent: self.parent_plasma,
        }
    }

    /// The pending batches of `address`; during a reorg those of before it that are still pending.
    fn layers_for_readers(&self, address: Address) -> &[PoolLayer] {
        match self.window {
            Some(ref window) => window.layers(address),
            None => self.managers.get(&address).map_or(&[], |m| &m.layers),
        }
    }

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
    /// Single `L4` mutex protecting all mutable pool state, DP context and recency rule
    /// (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1).
    pub(crate) ap_mu: Mutex<PoolState>,
    /// Exact count of uncommitted blocks currently held across all managers; enables the
    /// lock-free `uncommitted_count == 0` IBD fast-path.
    uncommitted_count: AtomicUsize,
    /// Pending batches across all managers, what the pool-wide block cap counts
    /// (`AccountPool.totalBlocks`). Written only under `ap_mu`.
    uncommitted_batches: AtomicUsize,
    /// Those of `uncommitted_count` that users sent (`AccountPool.userBlocksAtomic`). Written only
    /// under `ap_mu`.
    uncommitted_user_blocks: AtomicUsize,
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
                    priced_at: HashHeight::ZERO,
                    dynamic_plasma: None,
                    parent_plasma: None,
                    cache_at: None,
                    spork_index: None,
                    acknowledgement: None,
                    acknowledgement_err: None,
                },
                lock_rank::L4,
            ),
            uncommitted_count: AtomicUsize::new(0),
            uncommitted_batches: AtomicUsize::new(0),
            uncommitted_user_blocks: AtomicUsize::new(0),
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
        let mut total = Counts::default();
        for (&address, manager) in &state.managers {
            let counts = manager.counts(address);
            total.blocks += counts.blocks;
            total.batches += counts.batches;
            total.user_blocks += counts.user_blocks;
        }
        for (counter, total) in self.counters(total) {
            counter.store(total, Ordering::Release);
        }
    }

    /// Accounts for one manager going from `before` to `after`, so that a single admission does
    /// not cost a walk over the whole pool.
    fn adjust_uncommitted_count(&self, before: Counts, after: Counts) {
        for ((counter, before), (_, after)) in
            self.counters(before).into_iter().zip(self.counters(after))
        {
            // Only ever written under `ap_mu`, so load + store is not a lost update.
            let next = counter.load(Ordering::Acquire) + after - before;
            counter.store(next, Ordering::Release);
        }
    }

    /// Each counter of the pool with its number in `counts`.
    fn counters(&self, counts: Counts) -> [(&AtomicUsize, usize); 3] {
        [
            (&self.uncommitted_count, counts.blocks),
            (&self.uncommitted_batches, counts.batches),
            (&self.uncommitted_user_blocks, counts.user_blocks),
        ]
    }

    /// Recomputes the cached Dynamic Plasma pricing context from the committed frontier momentum
    /// (`ap.refreshDynamicPlasma`).
    ///
    /// Reads the frontier store OUTSIDE `ap_mu` (`L4`) before publishing under `ap_mu`.
    pub fn refresh_dynamic_plasma(&self) {
        let spork_index = self.ap_mu.lock().spork_index.clone();
        let prices = self.committed_prices(spork_index.as_deref());
        self.ap_mu.lock().set_prices(prices);
    }

    /// Reads the acknowledgement recency rule for the committed frontier so inserts after start-up
    /// are checked before the first momentum event (`ap.primeAcknowledgement`).
    pub fn prime_acknowledgement(&self) {
        let mut state = self.ap_mu.lock();
        self.refresh_acknowledgement_locked(&mut state);
    }

    /// The prices at the committed frontier.
    fn committed_prices(&self, spork_index: Option<&SporkIndex>) -> FloorPrices {
        let store = self.stable.get_frontier_momentum_store();
        store.map_or_else(FloorPrices::default, |store| {
            self.prices_at(&store, spork_index)
        })
    }

    /// The prices at the frontier of `store`; what can't be read is left out.
    fn prices_at<S: KvRead>(
        &self,
        store: &MomentumStore<S>,
        spork_index: Option<&SporkIndex>,
    ) -> FloorPrices {
        let mut prices = FloorPrices::default();
        if let Err(err) = self.read_prices(store, spork_index, &mut prices) {
            zwarn!(
                target: targets::CHAIN,
                module = "account-pool",
                reason = %err,
                "using legacy plasma-ratio comparator"
            );
        }
        prices
    }

    fn read_prices<S: KvRead>(
        &self,
        store: &MomentumStore<S>,
        spork_index: Option<&SporkIndex>,
        prices: &mut FloorPrices,
    ) -> Result<(), ChainError> {
        prices.frontier = store.get_frontier_identifier()?;
        let spork = &self.params.spork_ids.dynamic_plasma;
        // The index can be ahead of the store, so it is asked for the height of the store.
        let is_active = match spork_index {
            Some(index) => index.is_spork_active(&spork.spork_id, prices.frontier.height),
            None => store.is_spork_active(spork)?,
        };
        if !is_active {
            return Ok(());
        }
        let frontier = store
            .get_frontier_momentum()?
            .ok_or_else(|| ChainError::Other("frontier momentum is nil".into()))?;
        let config = store.get_plasma_variables()?;
        prices.next = Some(DynamicPlasma::new(&frontier, config));
        // Without the parent a block has to pay the price of the frontier
        // (`MomentumStore.FrontierParentPrices`).
        if frontier.height > 1 {
            let parent = store.get_momentum_by_height(frontier.height - 1);
            prices.parent = parent
                .ok()
                .flatten()
                .filter(|parent| parent.hash == frontier.previous_hash)
                .map(|parent| DynamicPlasma::new(&parent, config));
        }
        Ok(())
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

    /// Refuses a block of a peer that the pool has already, or whose account has nothing pending
    /// and which cannot pay the price of the frontier or of its parent. Neither needs a look at
    /// its signature, its proof of work or the chain; a block that passes is still unchecked
    /// (`admitAccountBlockWithPreverified`).
    ///
    /// The prices are those at the frontier of `store`, on which the block is going to be checked.
    pub fn screen_gossiped<S: KvRead>(
        &self,
        store: &MomentumStore<S>,
        block: &AccountBlock,
    ) -> Result<(), ChainError> {
        let state = self.ap_mu.lock();
        if let Some(manager) = state.managers.get(&block.address) {
            let pending = manager.blocks.get(&block.height);
            if pending.is_some_and(|p| p.hash == block.hash && !corrects_contract_plasma(block, p))
            {
                return Err(ChainError::BlockAlreadyInPool);
            }
            if !manager.layers.is_empty() {
                // It may replace one of them, which depends on more than the floor price.
                return Ok(());
            }
        }
        let cheapest = AccountBlock {
            address: block.address,
            fused_plasma: block.fused_plasma,
            difficulty: block.difficulty,
            base_plasma: min_base_plasma(block),
            ..AccountBlock::default()
        };
        let (known, spork_index) = (state.prices(), state.spork_index.clone());
        drop(state);
        // Not the same while a new momentum is being announced.
        let prices = match store.get_frontier_identifier() {
            Ok(frontier) if frontier == known.frontier => known,
            _ => self.prices_at(store, spork_index.as_deref()),
        };
        prices.check(&cheapest, PriceGrace::ParentMomentum)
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
        self.adjust_uncommitted_count(manager.counts(address), Counts::default());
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
            .map_or_else(Counts::default, |manager| manager.counts(address));
        let res = self.insert_transaction_locked(state, transaction, admission);

        let after = state
            .managers
            .get(&address)
            .map_or_else(Counts::default, |manager| manager.counts(address));
        self.adjust_uncommitted_count(before, after);
        if after.batches == 0 {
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
            // Nothing is admitted here, so a running reorg is no reason to refuse it.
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
                    state.prices().check(&transaction.block, grace)?;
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
        let prices = self.committed_prices(spork_index.as_deref());

        let mut state = self.ap_mu.lock();
        state.set_prices(prices);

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

    /// Inserts a block of a momentum. No pool rule can refuse it; only a block that does not link
    /// to its account's chain is refused. An identical pending block is a no-op, and one with the
    /// same identifier but other bytes is replaced without losing later blocks.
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
    /// older than confirmed state, unknown (`RS-02`: `0` manager allocations on miss) or not
    /// readable. [`Self::get_account_store_at`] tells the last one apart.
    pub fn get_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Option<PoolAccountStore> {
        self.find_account_store(address, identifier)
            .unwrap_or_else(|err| {
                zwarn!(
                    target: targets::CHAIN,
                    module = "account-pool",
                    address = %address,
                    reason = %err,
                    "unable to read stable account identifier"
                );
                None
            })
    }

    /// The account store a block that follows `identifier` is checked and executed on
    /// (`verifier.Context.AccountStoreAt`), or `None` if neither the pool nor `frontier` has
    /// that block last. `frontier` is what the caller works with: a momentum inserted since may
    /// have taken the pool further.
    pub fn get_account_store_at<S>(
        &self,
        frontier: &MomentumStore<S>,
        address: Address,
        identifier: HashHeight,
    ) -> Result<Option<PoolAccountStore>, ChainError>
    where
        S: KvRead + Clone + Send + Sync + 'static,
    {
        if let Some(store) = self.find_account_store(address, identifier)? {
            return Ok(Some(store));
        }
        let prefix = get_account_store_prefix(address);
        let confirmed = Arc::new(PrefixedKv::new(frontier.kv().clone(), prefix));
        let confirmed = AccountStore::new(address, view_with(confirmed, &[])?);
        Ok((confirmed.identifier()? == identifier).then_some(confirmed))
    }

    fn find_account_store(
        &self,
        address: Address,
        identifier: HashHeight,
    ) -> Result<Option<PoolAccountStore>, ChainError> {
        let state = self.ap_mu.lock();

        let stable = self.get_stable_account_store(address);
        let stable_identifier = stable.identifier()?;
        if stable_identifier == identifier {
            return Ok(Some(stable));
        } else if stable_identifier.height > identifier.height {
            zinfo!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                stable_identifier = ?stable_identifier,
                reason = "older than most stable account",
                "unable to get account store"
            );
            return Ok(None);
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
            return Ok(None);
        };
        let Some(layers) = manager.layers_up_to(identifier) else {
            let frontier = manager.frontier_identifier();
            zinfo!(
                target: targets::CHAIN,
                module = "account-pool",
                address = %address,
                frontier_identifier = ?frontier,
                reason = "missing-db",
                "unable to get account store"
            );
            return Ok(None);
        };
        if layers.len() == manager.layers.len() {
            return Ok(Some(AccountStore::new(address, manager.frontier_view())));
        }
        // An older state is put together for this reader alone, while others use the pool.
        let stable = Arc::clone(&manager.stable);
        let patches: Vec<_> = layers
            .iter()
            .map(|layer| Arc::clone(&layer.patch))
            .collect();
        drop(state);
        let changes = Arc::new(changes_of(patches.iter().map(|patch| &**patch)));
        let view = AccountKvView::Pooled(PooledAccountView::new(stable, changes));
        Ok(Some(AccountStore::new(address, view)))
    }

    /// Returns the frontier [`PoolAccountStore`] for `address` (lock-free [`StableAccountView`]
    /// when `uncommitted_count == 0`, or pooled overlay view when pending blocks exist). During a
    /// reorg, blocks that its end brings back can be missing.
    pub fn get_frontier_account_store(&self, address: Address) -> PoolAccountStore {
        if self.uncommitted_count.load(Ordering::Acquire) == 0 {
            return self.get_stable_account_store(address);
        }
        let state = self.ap_mu.lock();
        self.get_frontier_account_store_locked(&state, address)
    }

    /// Like [`Self::get_frontier_account_store`], but for readers that no reorg waits for
    /// (`AccountPool.GetFrontierAccountStore`). While one runs, they don't see what the rollback
    /// left of the pool, but the blocks of before it, as far as they follow what is confirmed now.
    ///
    /// The import needs the pool's lock too, so that is released before the store is read.
    pub fn get_account_store_for_readers(&self, address: Address) -> PoolAccountStore {
        let state = self.ap_mu.lock();
        let Some(ref window) = state.window else {
            return self.get_frontier_account_store_locked(&state, address);
        };
        let batches = listed_batches(window.layers(address));
        let stable = self.stable.get_stable_account_kv(address);
        drop(state);
        let view = view_with(Arc::clone(&stable), &batches)
            .unwrap_or_else(|_| AccountKvView::Stable(StableAccountView::new(stable)));
        AccountStore::new(address, view)
    }

    /// What a reader sees of `address` that has `store` already: what is confirmed there, with the
    /// pending blocks that follow it (`AccountPool.FrontierAccountStoreOverMomentumStoreErr`).
    /// Whatever is inserted meanwhile, this and what else it reads from `store` are of one
    /// frontier.
    pub fn get_account_store_over<S>(
        &self,
        store: &MomentumStore<S>,
        address: Address,
    ) -> Result<PoolAccountStore, ChainError>
    where
        S: KvRead + Clone + Send + Sync + 'static,
    {
        let batches = listed_batches(self.ap_mu.lock().layers_for_readers(address));
        let prefix = get_account_store_prefix(address);
        let stable = Arc::new(PrefixedKv::new(store.kv().clone(), prefix));
        Ok(AccountStore::new(address, view_with(stable, &batches)?))
    }

    /// Returns all uncommitted account blocks, account by account in ascending address order
    /// (`AccountPool.GetAllUncommittedAddresses`); during a reorg those from before it that no
    /// momentum of the new chain settled.
    pub fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        let state = self.ap_mu.lock();
        let managers = match state.window {
            Some(ref window) => &window.managers,
            None => &state.managers,
        };
        let mut addresses: Vec<Address> = managers.keys().copied().collect();
        addresses.sort_unstable();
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

    /// Reports whether any user (non-embedded) account has a pending block, without a lock: it is
    /// asked for every momentum (`AccountPool.HasAnyUncommittedUserBlocks`).
    #[inline]
    pub fn has_any_uncommitted_user_blocks(&self) -> bool {
        self.uncommitted_user_blocks.load(Ordering::Acquire) > 0
    }

    /// Reports whether `address` has a pending block (`AccountPool.HasUncommittedBlocks`); during a
    /// reorg one that [`Self::get_account_store_for_readers`] considers.
    pub fn has_uncommitted_blocks(&self, address: Address) -> bool {
        !self.ap_mu.lock().layers_for_readers(address).is_empty()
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
            self.0.halt_admissions(format_args!(
                "{CANONICAL_STATE_UNCERTAIN}: panic inside momentum reorg window"
            ));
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
pub(crate) fn check_block_links(block: &AccountBlock) -> Result<HashHeight, ChainError> {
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

impl MomentumEventListener for AccountPool {
    fn insert_momentum(&self, detailed: &DetailedMomentum) {
        let spork_index = self.ap_mu.lock().spork_index.clone();
        let prices = self.committed_prices(spork_index.as_deref());

        let mut state = self.ap_mu.lock();
        state.set_prices(prices);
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
