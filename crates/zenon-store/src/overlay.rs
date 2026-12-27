//! Lock-free single-owner [`FlatOverlay`], zero-alloc [`AccountKeyBuf`], [`StateView`],
//! `DoubleEndedIterator` merge cursor, and `ChainCache` 1-byte presence-tag helpers.
//!
//! Replaces `MemDb(RwLock<BTreeMap>)`, `MergedDb`, `EnableDeleteDb`, `SkipDeletedDb`,
//! `SubDb`, and `DisableNotFoundDb` (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §4.3.4, §4.4.1).

use std::cmp::Ordering;
use std::ops::Deref;

use zenon_common::hash::{process_wyhash_secret, WyHash64};
use zenon_common::storage::{
    read_range_over, KvEntries, KvError, KvIter as StorageKvIter, KvWrites,
};
use zenon_common::types::{Address, Hash};

use crate::batch_committer::{FrontierView, PinnedStagedView, StagedBatchView};
use crate::engine::{prefix_upper_bound, KvIter, StateSnapshot, TableId};
use crate::error::StoreError;
use crate::historical::HistoricalView;
use crate::patch::{Patch, PatchHasher};

/// Presence tag byte prepended to live values in `TableId::ChainCache` on disk (`[0x01] || val`).
///
/// Distinguishes a live empty payload (`Some(&[])` -> 1-byte `[0x01]`, e.g. zero-shadow written
/// by `CacheExtractor::delete` at height `h`) from a physically absent/pruned key (`None`).
pub const CACHE_PRESENT_TAG: u8 = 0x01;

/// Encodes a logical `ChainCache` value with the 1-byte [`CACHE_PRESENT_TAG`] prefix.
#[inline]
#[must_use]
pub fn encode_cache_value(val: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + val.len());
    out.push(CACHE_PRESENT_TAG);
    out.extend_from_slice(val);
    out
}

/// Appends a logical `ChainCache` value with [`CACHE_PRESENT_TAG`] into a reusable buffer.
#[inline]
pub fn encode_cache_value_into(val: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(1 + val.len());
    out.push(CACHE_PRESENT_TAG);
    out.extend_from_slice(val);
}

/// Decodes a raw on-disk `TableId::ChainCache` value, stripping [`CACHE_PRESENT_TAG`].
///
/// Returns [`StoreError::Corrupt`] if `raw` is empty or does not begin with `0x01`.
#[inline]
pub fn decode_cache_value(raw: &[u8]) -> Result<&[u8], StoreError> {
    match raw.split_first() {
        Some((&CACHE_PRESENT_TAG, payload)) => Ok(payload),
        Some((&tag, _)) => Err(StoreError::Corrupt(format!(
            "chain_cache value has invalid tag 0x{tag:02x} (expected 0x{CACHE_PRESENT_TAG:02x})"
        ))),
        None => Err(StoreError::Corrupt(
            "chain_cache value is empty (missing 0x01 present tag)".into(),
        )),
    }
}

// ---------------------------------------------------------------------------
// AccountKeyBuf: Zero-alloc [u8; 128] stack key assembly with Vec fallback
// ---------------------------------------------------------------------------

const STACK_KEY_CAP: usize = 128;

/// Stack-allocated `[u8; 128]` key assembly buffer with transparent heap fallback for rare
/// keys longer than 128 bytes (eliminating `SubDb::join_bytes` heap allocations on hot paths).
#[derive(Clone, Debug)]
pub struct AccountKeyBuf {
    stack: [u8; STACK_KEY_CAP],
    len: usize,
    heap: Option<Vec<u8>>,
}

impl Default for AccountKeyBuf {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl AccountKeyBuf {
    /// Creates an empty stack-backed key buffer (`0` heap allocations).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            stack: [0u8; STACK_KEY_CAP],
            len: 0,
            heap: None,
        }
    }

    /// Resets the buffer length to zero while keeping any allocated capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
        if let Some(ref mut v) = self.heap {
            v.clear();
        }
    }

    /// Appends a single byte.
    #[inline]
    pub fn push(&mut self, byte: u8) {
        self.extend(&[byte]);
    }

    /// Appends `bytes`, remaining on the stack while total length `<= 128`.
    #[inline]
    pub fn extend(&mut self, bytes: &[u8]) {
        if let Some(ref mut v) = self.heap {
            v.extend_from_slice(bytes);
            return;
        }
        let new_len = self.len.saturating_add(bytes.len());
        if new_len <= STACK_KEY_CAP {
            self.stack[self.len..new_len].copy_from_slice(bytes);
            self.len = new_len;
        } else {
            let mut v = Vec::with_capacity(new_len);
            v.extend_from_slice(&self.stack[..self.len]);
            v.extend_from_slice(bytes);
            self.heap = Some(v);
        }
    }

    /// Concatenates `parts` into a single stack-first key buffer.
    #[must_use]
    pub fn from_parts(parts: &[&[u8]]) -> Self {
        let mut buf = Self::new();
        for part in parts {
            buf.extend(part);
        }
        buf
    }

    /// Builds an `AccountStore` logical key `[0x03] || addr[20] || subkey`.
    #[must_use]
    pub fn account_key(addr: &Address, subkey: &[u8]) -> Self {
        Self::from_parts(&[&[0x03], addr.as_bytes(), subkey])
    }

    /// Builds a `Mailbox` logical key `[0x04] || addr[20] || subkey`.
    #[must_use]
    pub fn mailbox_key(addr: &Address, subkey: &[u8]) -> Self {
        Self::from_parts(&[&[0x04], addr.as_bytes(), subkey])
    }

    /// Borrows the assembled key bytes.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        match &self.heap {
            Some(v) => v.as_slice(),
            None => &self.stack[..self.len],
        }
    }

    /// Returns `true` if this buffer spilled onto the heap (`> 128` bytes).
    #[inline]
    #[must_use]
    pub fn is_heap_allocated(&self) -> bool {
        self.heap.is_some()
    }
}

impl Deref for AccountKeyBuf {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[u8]> for AccountKeyBuf {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

// ---------------------------------------------------------------------------
// Bidirectional 2-way merge iterator (`MergedKvIter`: overlay over base `KvIter`)
// ---------------------------------------------------------------------------

/// One key/value item yielded by [`KvIter`].
pub(crate) type KvItem = Result<(Vec<u8>, Vec<u8>), StoreError>;

/// `DoubleEndedIterator` adapter with independent front and back single-element peek slots
/// over any [`KvIter`].
pub(crate) struct PeekBothEnds {
    inner: KvIter,
    front: Option<KvItem>,
    back: Option<KvItem>,
}

impl PeekBothEnds {
    pub(crate) fn new(inner: KvIter) -> Self {
        Self {
            inner,
            front: None,
            back: None,
        }
    }

    pub(crate) fn peek_front(&mut self) -> Option<&KvItem> {
        if self.front.is_none() {
            self.front = self.inner.next().or_else(|| self.back.take());
        }
        self.front.as_ref()
    }

    pub(crate) fn next_front(&mut self) -> Option<KvItem> {
        if let Some(item) = self.front.take() {
            return Some(item);
        }
        self.inner.next().or_else(|| self.back.take())
    }

    pub(crate) fn peek_back(&mut self) -> Option<&KvItem> {
        if self.back.is_none() {
            self.back = self.inner.next_back().or_else(|| self.front.take());
        }
        self.back.as_ref()
    }

    pub(crate) fn next_back_item(&mut self) -> Option<KvItem> {
        if let Some(item) = self.back.take() {
            return Some(item);
        }
        self.inner.next_back().or_else(|| self.front.take())
    }
}

/// Bidirectional 2-way merge between a sorted overlay slice (`Some(v)` = live override,
/// `None` = tombstone suppressing `base`) and an underlying [`KvIter`].
pub(crate) struct MergedKvIter {
    overlay: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    ov_front: usize,
    ov_back: usize,
    base: PeekBothEnds,
}

impl MergedKvIter {
    /// Creates a `DoubleEndedIterator` merging sorted unique `overlay` entries over `base`.
    pub(crate) fn new(overlay: Vec<(Vec<u8>, Option<Vec<u8>>)>, base: KvIter) -> Self {
        let ov_back = overlay.len();
        Self {
            overlay,
            ov_front: 0,
            ov_back,
            base: PeekBothEnds::new(base),
        }
    }
}

impl Iterator for MergedKvIter {
    type Item = Result<(Vec<u8>, Vec<u8>), StoreError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let has_ov = self.ov_front < self.ov_back;
            let base_state = match self.base.peek_front() {
                None => None,
                Some(Err(_)) => return self.base.next_front(),
                Some(Ok((bk, _))) => Some(bk.as_slice()),
            };

            match (has_ov, base_state) {
                (false, None) => return None,
                (false, Some(_)) => return self.base.next_front(),
                (true, None) => {
                    let idx = self.ov_front;
                    self.ov_front += 1;
                    let (k, opt_v) = std::mem::take(&mut self.overlay[idx]);
                    if let Some(v) = opt_v {
                        return Some(Ok((k, v)));
                    }
                }
                (true, Some(bk)) => {
                    let ok = self.overlay[self.ov_front].0.as_slice();
                    match ok.cmp(bk) {
                        Ordering::Less => {
                            let idx = self.ov_front;
                            self.ov_front += 1;
                            let (k, opt_v) = std::mem::take(&mut self.overlay[idx]);
                            if let Some(v) = opt_v {
                                return Some(Ok((k, v)));
                            }
                        }
                        Ordering::Greater => return self.base.next_front(),
                        Ordering::Equal => {
                            // Overlay shadows base (consume both; skip if tombstone).
                            let _ = self.base.next_front();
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
    }
}

impl DoubleEndedIterator for MergedKvIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        loop {
            let has_ov = self.ov_front < self.ov_back;
            let base_state = match self.base.peek_back() {
                None => None,
                Some(Err(_)) => return self.base.next_back_item(),
                Some(Ok((bk, _))) => Some(bk.as_slice()),
            };

            match (has_ov, base_state) {
                (false, None) => return None,
                (false, Some(_)) => return self.base.next_back_item(),
                (true, None) => {
                    self.ov_back -= 1;
                    let idx = self.ov_back;
                    let (k, opt_v) = std::mem::take(&mut self.overlay[idx]);
                    if let Some(v) = opt_v {
                        return Some(Ok((k, v)));
                    }
                }
                (true, Some(bk)) => {
                    let ok = self.overlay[self.ov_back - 1].0.as_slice();
                    match ok.cmp(bk) {
                        Ordering::Greater => {
                            self.ov_back -= 1;
                            let idx = self.ov_back;
                            let (k, opt_v) = std::mem::take(&mut self.overlay[idx]);
                            if let Some(v) = opt_v {
                                return Some(Ok((k, v)));
                            }
                        }
                        Ordering::Less => return self.base.next_back_item(),
                        Ordering::Equal => {
                            // Overlay shadows base (consume both; skip if tombstone).
                            let _ = self.base.next_back_item();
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
    }
}

// ---------------------------------------------------------------------------
// StateView<'base>: Unified read-only base backing `FlatOverlay`
// ---------------------------------------------------------------------------

/// Read-only state view layered beneath a [`FlatOverlay`].
#[derive(Clone, Copy)]
pub enum StateView<'base> {
    /// Empty base (returns `Ok(None)` for all keys and empty iterators).
    Empty,
    /// Live committed frontier (`HotStateCache[T] -> StateSnapshot[T] + HeightLog`).
    Frontier(&'base FrontierView),
    /// Stage-4 view (`B_staging -> B_frozen -> HotStateCache[T] -> StateSnapshot[T] + HeightLog`).
    Staged(&'base StagedBatchView<'base>),
    /// Immutable owned-snapshot Stage-4 view (`PinnedStagedView`).
    Pinned(&'base PinnedStagedView),
    /// Lock-free reconstructed ancestor view (`h_target <= frontier_height`).
    Historical(&'base HistoricalView),
    /// Direct raw [`StateSnapshot`] (note: `ChainCache` entries are decoded via `decode_cache_value`
    /// only when reading through `Frontier`/`Staged`/`Pinned`; direct `Snapshot` returns raw table bytes).
    Snapshot(&'base dyn StateSnapshot),
}

impl StateView<'_> {
    /// Looks up `key` in `table`.
    pub fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        match self {
            Self::Empty => Ok(None),
            Self::Frontier(v) => v.get(table, key),
            Self::Staged(v) => v.get(table, key),
            Self::Pinned(v) => v.get(table, key),
            Self::Historical(v) => v.get(table, key),
            Self::Snapshot(s) => s.get(table, key),
        }
    }

    /// Returns a bidirectional iterator over `[start, end)` in `table` (`end.is_empty()` = unbounded).
    pub fn range(&self, table: TableId, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        match self {
            Self::Empty => Ok(Box::new(std::iter::empty())),
            Self::Frontier(v) => v.range(table, start, end),
            Self::Staged(v) => v.range(table, start, end),
            Self::Pinned(v) => v.range(table, start, end),
            Self::Historical(v) => v.range(table, start, end),
            Self::Snapshot(s) => s.range(table, start, end),
        }
    }

    /// Returns the first `limit` entries of `[start, end)` in `table` (`end.is_empty()` = unbounded).
    fn read_range(
        &self,
        table: TableId,
        start: &[u8],
        end: &[u8],
        limit: usize,
    ) -> Result<KvEntries, StoreError> {
        match self {
            Self::Staged(v) => v.read_range(table, start, end, limit),
            Self::Pinned(v) => v.read_range(table, start, end, limit),
            Self::Historical(v) => v.read_range(table, start, end, limit),
            Self::Empty | Self::Frontier(_) | Self::Snapshot(_) => {
                self.range(table, start, end)?.take(limit).collect()
            }
        }
    }

    /// Returns a bidirectional iterator over all keys in `table` starting with `prefix`.
    pub fn prefix_iter(&self, table: TableId, prefix: &[u8]) -> Result<KvIter, StoreError> {
        let end = prefix_upper_bound(prefix).unwrap_or_default();
        self.range(table, prefix, &end)
    }

    /// Returns a descending-order iterator over all keys in `table` starting with `prefix`
    /// (used by `ChainCache::find_value` reverse prefix seek).
    pub fn reverse_prefix_iter(&self, table: TableId, prefix: &[u8]) -> Result<KvIter, StoreError> {
        Ok(Box::new(self.prefix_iter(table, prefix)?.rev()))
    }
}

// ---------------------------------------------------------------------------
// OpenIndex: Zero-tombstone open-addressed table using per-process WyHash64
// ---------------------------------------------------------------------------

const EMPTY_SLOT: u32 = u32::MAX;

struct OpenIndex {
    slots: Vec<u32>,
    count: usize,
    secret: [u64; 4],
}

impl OpenIndex {
    fn new() -> Self {
        Self {
            slots: vec![EMPTY_SLOT; 32],
            count: 0,
            secret: process_wyhash_secret(),
        }
    }

    fn clear(&mut self) {
        self.slots.fill(EMPTY_SLOT);
        self.count = 0;
    }

    #[inline]
    fn hash_key(&self, key: &[u8]) -> u64 {
        WyHash64::hash_bytes_with_secret(key, self.secret)
    }

    #[inline]
    fn find(
        &self,
        key: &[u8],
        key_hash: u64,
        arena: &[u8],
        entries: &[OverlayEntry],
    ) -> Option<u32> {
        let mask = self.slots.len() - 1;
        let mut pos = (key_hash as usize) & mask;
        loop {
            let slot = self.slots[pos];
            if slot == EMPTY_SLOT {
                return None;
            }
            let e = &entries[slot as usize];
            if e.key_hash == key_hash && e.key_slice(arena) == key {
                return Some(slot);
            }
            pos = (pos + 1) & mask;
        }
    }

    fn insert(&mut self, entry_idx: u32, key_hash: u64, entries: &[OverlayEntry]) {
        if (self.count + 1) * 10 >= self.slots.len() * 7 {
            self.grow(entries);
        }
        let mask = self.slots.len() - 1;
        let mut pos = (key_hash as usize) & mask;
        while self.slots[pos] != EMPTY_SLOT {
            pos = (pos + 1) & mask;
        }
        self.slots[pos] = entry_idx;
        self.count += 1;
    }

    fn grow(&mut self, entries: &[OverlayEntry]) {
        let new_cap = (self.slots.len() * 2).max(32);
        let mask = new_cap - 1;
        let mut next = vec![EMPTY_SLOT; new_cap];
        for &slot in &self.slots {
            if slot == EMPTY_SLOT {
                continue;
            }
            let mut pos = (entries[slot as usize].key_hash as usize) & mask;
            while next[pos] != EMPTY_SLOT {
                pos = (pos + 1) & mask;
            }
            next[pos] = slot;
        }
        self.slots = next;
    }
}

// ---------------------------------------------------------------------------
// FlatOverlay<'base>: Lock-free pooled arena + undo-log overlay
// ---------------------------------------------------------------------------

/// Overlay mutation state for an entry in [`FlatOverlay`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueSpan {
    /// Live value stored at `arena[off..off + len]` (`len == 0` is a live empty slice).
    Live { off: u32, len: u32 },
    /// Explicit `delete(k)` tombstone (emits `0x00 || uvarint(|k|) || k` in `Patch::dump`).
    Deleted,
}

#[derive(Clone, Copy, Debug)]
struct OverlayEntry {
    key_off: u32,
    key_len: u32,
    key_hash: u64,
    /// `None` means untouched in this overlay (e.g., created after `save()` and reverted by
    /// `reset()`): `get()` MUST fall through to `base`, and `Patch`/`ChangesHash` MUST omit it!
    val: Option<ValueSpan>,
}

impl OverlayEntry {
    #[inline]
    fn key_slice<'a>(&self, arena: &'a [u8]) -> &'a [u8] {
        let start = self.key_off as usize;
        &arena[start..start + self.key_len as usize]
    }
}

#[derive(Clone, Copy, Debug)]
struct UndoEntry {
    entry_idx: u32,
    prev_val: Option<ValueSpan>,
}

/// Lock-free single-owner execution overlay backed by a pooled byte arena, per-process
/// WyHash64 [`OpenIndex`], and O(Δ) [`save`]/[`reset`]/[`done`] undo log.
pub struct FlatOverlay<'base> {
    base: StateView<'base>,
    table: TableId,
    arena: Vec<u8>,
    index: OpenIndex,
    entries: Vec<OverlayEntry>,
    undo_log: Vec<UndoEntry>,
    saved_cp: Option<usize>,
    sorted_dirty: bool,
    sorted_indices: Vec<u32>,
}

impl<'base> FlatOverlay<'base> {
    /// Creates a new empty [`FlatOverlay`] over `base` targeting `table`.
    #[must_use]
    pub fn new(base: StateView<'base>, table: TableId) -> Self {
        Self {
            base,
            table,
            arena: Vec::with_capacity(4096),
            index: OpenIndex::new(),
            entries: Vec::with_capacity(32),
            undo_log: Vec::new(),
            saved_cp: None,
            sorted_dirty: false,
            sorted_indices: Vec::new(),
        }
    }

    /// Creates a new [`FlatOverlay`] targeting [`TableId::NomState`].
    #[must_use]
    pub fn for_nom(base: StateView<'base>) -> Self {
        Self::new(base, TableId::NomState)
    }

    /// Returns the underlying [`StateView`].
    #[inline]
    #[must_use]
    pub const fn base(&self) -> StateView<'base> {
        self.base
    }

    /// Returns the [`TableId`] this overlay targets.
    #[inline]
    #[must_use]
    pub const fn table(&self) -> TableId {
        self.table
    }

    /// Clears all mutations and resets checkpoint state while keeping backing buffers for reuse.
    pub fn clear(&mut self) {
        self.arena.clear();
        self.index.clear();
        self.entries.clear();
        self.undo_log.clear();
        self.saved_cp = None;
        self.sorted_dirty = false;
        self.sorted_indices.clear();
    }

    /// Clears this overlay and rebinds its pooled buffers to a new base lifetime (`0` reallocs).
    #[must_use]
    pub fn rebind<'new_base>(
        mut self,
        new_base: StateView<'new_base>,
        table: TableId,
    ) -> FlatOverlay<'new_base> {
        self.clear();
        FlatOverlay {
            base: new_base,
            table,
            arena: self.arena,
            index: self.index,
            entries: self.entries,
            undo_log: self.undo_log,
            saved_cp: None,
            sorted_dirty: false,
            sorted_indices: self.sorted_indices,
        }
    }

    /// Records a checkpoint (`O(1)`). Subsequent `put`/`delete` calls can be reverted via [`Self::reset`].
    #[inline]
    pub fn save(&mut self) {
        self.saved_cp = Some(self.undo_log.len());
    }

    /// Commits mutations made since [`Self::save`] into this overlay and clears `saved_cp = None`.
    /// A subsequent [`Self::reset`] without a new [`Self::save`] is a strict no-op.
    #[inline]
    pub fn done(&mut self) {
        self.saved_cp = None;
        self.undo_log.clear();
    }

    /// Reverts all mutations since the last [`Self::save`] in reverse order and clears
    /// `saved_cp = None`. If `saved_cp` is `None`, this is a strict no-op
    /// (`TestReset_TwiceKeepsTheRestoredStore`).
    pub fn reset(&mut self) {
        let Some(cp) = self.saved_cp.take() else {
            return;
        };
        for undo in self.undo_log[cp..].iter().rev() {
            self.entries[undo.entry_idx as usize].val = undo.prev_val;
        }
        self.undo_log.clear();
        self.sorted_dirty = true;
    }

    /// Returns `true` if a [`Self::save`] checkpoint is currently active.
    #[inline]
    #[must_use]
    pub const fn has_checkpoint(&self) -> bool {
        self.saved_cp.is_some()
    }

    fn alloc_arena_bytes(&mut self, bytes: &[u8]) -> (u32, u32) {
        let off = u32::try_from(self.arena.len()).expect("FlatOverlay arena exceeded 4 GiB");
        let len = u32::try_from(bytes.len()).expect("FlatOverlay value exceeded 4 GiB");
        self.arena.extend_from_slice(bytes);
        (off, len)
    }

    /// Inserts or overwrites `key -> val` in this overlay (`val = &[]` is a live empty value).
    pub fn put(&mut self, key: &[u8], val: &[u8]) {
        let key_hash = self.index.hash_key(key);
        let (val_off, val_len) = self.alloc_arena_bytes(val);
        let new_val = Some(ValueSpan::Live {
            off: val_off,
            len: val_len,
        });
        self.write_span(key, key_hash, new_val);
    }

    /// Marks `key` as deleted (`Some(ValueSpan::Deleted)`), unconditionally emitting
    /// `0x00 || uvarint(|k|) || k` in [`Self::into_sorted_patch`] and [`Self::stream_changes_hash`]
    /// even if `key` was absent in `base` (`EnableDeleteDb(full_delete=false)` parity).
    pub fn delete(&mut self, key: &[u8]) {
        let key_hash = self.index.hash_key(key);
        self.write_span(key, key_hash, Some(ValueSpan::Deleted));
    }

    fn write_span(&mut self, key: &[u8], key_hash: u64, new_val: Option<ValueSpan>) {
        if let Some(idx) = self.index.find(key, key_hash, &self.arena, &self.entries) {
            let entry = &mut self.entries[idx as usize];
            if self.saved_cp.is_some() {
                self.undo_log.push(UndoEntry {
                    entry_idx: idx,
                    prev_val: entry.val,
                });
            }
            entry.val = new_val;
        } else {
            let (key_off, key_len) = self.alloc_arena_bytes(key);
            let idx = u32::try_from(self.entries.len()).expect("FlatOverlay entries exceeded u32");
            self.entries.push(OverlayEntry {
                key_off,
                key_len,
                key_hash,
                val: new_val,
            });
            self.index.insert(idx, key_hash, &self.entries);
            if self.saved_cp.is_some() {
                self.undo_log.push(UndoEntry {
                    entry_idx: idx,
                    prev_val: None,
                });
            }
        }
        self.sorted_dirty = true;
    }

    /// Replays all operations from `patch` into this overlay in insertion order.
    pub fn apply_patch(&mut self, patch: &Patch) {
        for (k, opt_v) in patch.iter() {
            match opt_v {
                Some(v) => self.put(k, v),
                None => self.delete(k),
            }
        }
    }

    /// Zero-copy probe of overlay-local mutations ONLY:
    /// - `None`: `key` is untouched in this overlay (either never written or reverted by `reset()`).
    /// - `Some(Some(slice))`: `key` has a live value in this overlay.
    /// - `Some(None)`: `key` was explicitly deleted in this overlay.
    #[inline]
    #[must_use]
    pub fn get_local(&self, key: &[u8]) -> Option<Option<&[u8]>> {
        let key_hash = self.index.hash_key(key);
        let idx = self.index.find(key, key_hash, &self.arena, &self.entries)?;
        match self.entries[idx as usize].val? {
            ValueSpan::Live { off, len } => {
                let start = off as usize;
                Some(Some(&self.arena[start..start + len as usize]))
            }
            ValueSpan::Deleted => Some(None),
        }
    }

    /// Looks up `key`, checking active overlay mutations first and falling through to `base`
    /// whenever `key` is absent or reverted to untouched (`val == None`).
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        if let Some(local) = self.get_local(key) {
            return Ok(local.map(|s| s.to_vec()));
        }
        self.base.get(self.table, key)
    }

    /// Returns `true` iff `key` is currently live in this overlay or its `base`.
    pub fn has(&self, key: &[u8]) -> Result<bool, StoreError> {
        if let Some(local) = self.get_local(key) {
            return Ok(local.is_some());
        }
        Ok(self.base.get(self.table, key)?.is_some())
    }

    /// Returns the number of currently active (non-untouched) mutations in this overlay.
    #[must_use]
    pub fn active_len(&self) -> usize {
        self.entries.iter().filter(|e| e.val.is_some()).count()
    }

    fn ensure_sorted(&mut self) {
        if !self.sorted_dirty {
            return;
        }
        self.sorted_indices.clear();
        for (i, entry) in self.entries.iter().enumerate() {
            if entry.val.is_some() {
                self.sorted_indices.push(i as u32);
            }
        }
        let arena = &self.arena;
        let entries = &self.entries;
        self.sorted_indices.sort_unstable_by(|&a, &b| {
            entries[a as usize]
                .key_slice(arena)
                .cmp(entries[b as usize].key_slice(arena))
        });
        self.sorted_dirty = false;
    }

    /// Computes exact `SHA3_256(Patch::dump())` by streaming sorted active overlay entries
    /// directly into a stack [`PatchHasher`] (`0` dump-buffer heap allocations!).
    pub fn stream_changes_hash(&mut self) -> Hash {
        self.ensure_sorted();
        let mut hasher = PatchHasher::new();
        for &idx in &self.sorted_indices {
            let e = &self.entries[idx as usize];
            let k = e.key_slice(&self.arena);
            match e.val {
                Some(ValueSpan::Live { off, len }) => {
                    let start = off as usize;
                    hasher.push(k, Some(&self.arena[start..start + len as usize]));
                }
                Some(ValueSpan::Deleted) => hasher.push(k, None),
                None => {}
            }
        }
        hasher.finish()
    }

    /// Materializes all active (non-untouched) mutations in ascending key order as a [`Patch`].
    ///
    /// Does not consume the pooled buffers, so the caller may immediately call [`Self::clear`].
    pub fn into_sorted_patch(&mut self) -> Patch {
        self.ensure_sorted();
        let mut patch = Patch::with_capacity(self.sorted_indices.len());
        for &idx in &self.sorted_indices {
            let e = &self.entries[idx as usize];
            let k = e.key_slice(&self.arena);
            match e.val {
                Some(ValueSpan::Live { off, len }) => {
                    let start = off as usize;
                    patch.put(k, &self.arena[start..start + len as usize]);
                }
                Some(ValueSpan::Deleted) => patch.delete(k),
                None => {}
            }
        }
        patch
    }

    /// Materializes a sorted [`Patch`] excluding any keys whose bytes match `skip_keys`
    /// (e.g. excluding account `[0x00..0x02]` frontier bookkeeping from `AccountBlock.ChangesHash`).
    pub fn into_sorted_patch_excluding(&mut self, skip_keys: &[&[u8]]) -> Patch {
        self.ensure_sorted();
        let mut patch = Patch::with_capacity(self.sorted_indices.len());
        for &idx in &self.sorted_indices {
            let e = &self.entries[idx as usize];
            let k = e.key_slice(&self.arena);
            if skip_keys.contains(&k) {
                continue;
            }
            match e.val {
                Some(ValueSpan::Live { off, len }) => {
                    let start = off as usize;
                    patch.put(k, &self.arena[start..start + len as usize]);
                }
                Some(ValueSpan::Deleted) => patch.delete(k),
                None => {}
            }
        }
        patch
    }

    /// What this overlay itself writes in `[start, end)` (`end.is_empty()` = unbounded), in order.
    fn local_range(&self, start: &[u8], end: &[u8]) -> KvWrites {
        let mut local = Vec::new();
        if !end.is_empty() && start >= end {
            return local;
        }
        if !self.sorted_dirty {
            let lo = self
                .sorted_indices
                .partition_point(|&i| self.entries[i as usize].key_slice(&self.arena) < start);
            let hi = if end.is_empty() {
                self.sorted_indices.len()
            } else {
                self.sorted_indices
                    .partition_point(|&i| self.entries[i as usize].key_slice(&self.arena) < end)
            };
            local.reserve(hi.saturating_sub(lo));
            for &idx in &self.sorted_indices[lo..hi] {
                let e = &self.entries[idx as usize];
                let v = match e.val {
                    Some(ValueSpan::Live { off, len }) => {
                        let s = off as usize;
                        Some(self.arena[s..s + len as usize].to_vec())
                    }
                    Some(ValueSpan::Deleted) => None,
                    None => continue,
                };
                local.push((e.key_slice(&self.arena).to_vec(), v));
            }
        } else {
            for e in &self.entries {
                let k = e.key_slice(&self.arena);
                if k < start || (!end.is_empty() && k >= end) {
                    continue;
                }
                let v = match e.val {
                    Some(ValueSpan::Live { off, len }) => {
                        let s = off as usize;
                        Some(self.arena[s..s + len as usize].to_vec())
                    }
                    Some(ValueSpan::Deleted) => None,
                    None => continue,
                };
                local.push((k.to_vec(), v));
            }
            local.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
        local
    }

    /// Returns a bidirectional 2-way merge iterator over `[start, end)` (`end.is_empty()` = unbounded),
    /// suppressing `Some(ValueSpan::Deleted)` entries while passing `None` untouched entries
    /// transparently through from `base`.
    pub fn range(&mut self, start: &[u8], end: &[u8]) -> Result<KvIter, StoreError> {
        if !end.is_empty() && start >= end {
            return Ok(Box::new(std::iter::empty()));
        }
        self.ensure_sorted();
        let local = self.local_range(start, end);
        let base_iter = self.base.range(self.table, start, end)?;
        Ok(Box::new(MergedKvIter::new(local, base_iter)))
    }

    /// Returns a bidirectional 2-way merge iterator over all keys starting with `prefix`.
    pub fn prefix_iter(&mut self, prefix: &[u8]) -> Result<KvIter, StoreError> {
        let end = prefix_upper_bound(prefix).unwrap_or_default();
        self.range(prefix, &end)
    }

    /// Returns a descending-order 2-way merge iterator over all keys starting with `prefix`.
    pub fn reverse_prefix_iter(&mut self, prefix: &[u8]) -> Result<KvIter, StoreError> {
        Ok(Box::new(self.prefix_iter(prefix)?.rev()))
    }
}

impl zenon_common::storage::KvRead for FlatOverlay<'_> {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        FlatOverlay::get(self, key).map_err(KvError::from)
    }

    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        FlatOverlay::has(self, key).map_err(KvError::from)
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<StorageKvIter<'a>, KvError> {
        let end = prefix_upper_bound(prefix).unwrap_or_default();
        let local = self.local_range(prefix, &end);
        let base_iter = self.base.range(self.table, prefix, &end)?;
        let merged = MergedKvIter::new(local, base_iter);
        Ok(Box::new(merged.map(|item| item.map_err(KvError::from))))
    }

    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        // All of these are in memory, as few as one momentum can change.
        let local = self.local_range(start, end);
        let entries = read_range_over(
            start,
            end,
            limit,
            |start, _, n| {
                let from = local.partition_point(|(key, _)| key.as_slice() < start);
                local[from..].iter().take(n).cloned().collect()
            },
            |start, end, n| self.base.read_range(self.table, start, end, n),
        );
        entries.map_err(KvError::from)
    }
}

impl zenon_common::storage::KvWrite for FlatOverlay<'_> {
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        FlatOverlay::put(self, key, value);
        Ok(())
    }

    fn delete(&mut self, key: &[u8]) -> Result<(), KvError> {
        FlatOverlay::delete(self, key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use zenon_common::storage::KvRead;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    use crate::engine::{MemEngine, StateBackend, WriteBatch};

    #[test]
    fn cache_present_tag_roundtrip_and_corrupt_rejection() {
        let empty = encode_cache_value(&[]);
        assert_eq!(empty, vec![0x01]);
        assert_eq!(decode_cache_value(&empty).unwrap(), b"");

        let mut reuse = Vec::new();
        encode_cache_value_into(b"plasma", &mut reuse);
        assert_eq!(reuse, b"\x01plasma");
        assert_eq!(decode_cache_value(&reuse).unwrap(), b"plasma");

        assert!(matches!(
            decode_cache_value(&[]),
            Err(StoreError::Corrupt(_))
        ));
        assert!(matches!(
            decode_cache_value(&[0x00, 0x01]),
            Err(StoreError::Corrupt(_))
        ));
    }

    #[test]
    fn account_key_buf_stack_fast_path_and_heap_spill() {
        let addr = Address::from([0x11u8; 20]);
        let k = AccountKeyBuf::account_key(&addr, &[0x04, 0xaa, 0xbb]);
        assert!(!k.is_heap_allocated());
        assert_eq!(k.len(), 24);
        assert_eq!(k[0], 0x03);
        assert_eq!(&k[1..21], &[0x11u8; 20]);
        assert_eq!(&k[21..24], &[0x04, 0xaa, 0xbb]);

        let mb = AccountKeyBuf::mailbox_key(&addr, b"sub");
        assert!(!mb.is_heap_allocated());
        assert_eq!(mb[0], 0x04);

        let long_sub = vec![0x77u8; 140];
        let spilled = AccountKeyBuf::account_key(&addr, &long_sub);
        assert!(spilled.is_heap_allocated());
        assert_eq!(spilled.len(), 1 + 20 + 140);
        assert_eq!(&spilled[21..], long_sub.as_slice());
    }

    #[test]
    fn overlay_save_reset_done_untouched_vs_tombstone_exactness() {
        let mem = MemEngine::new();
        let mut wb = WriteBatch::new();
        wb.put(TableId::NomState, b"base_keep".to_vec(), b"b0".to_vec());
        wb.put(TableId::NomState, b"base_mod".to_vec(), b"b1".to_vec());
        mem.commit_batch(wb).unwrap();
        let snap = mem.snapshot().unwrap();

        let mut ov = FlatOverlay::for_nom(StateView::Snapshot(&*snap));

        // 1. reset() before save() is a strict no-op.
        ov.put(b"pre", b"v0");
        ov.reset();
        assert_eq!(ov.get(b"pre").unwrap(), Some(b"v0".to_vec()));

        // 2. save() -> mutate untouched base key + new key + pre key -> reset():
        //    - untouched base key MUST revert to None (fall through to base & omitted from Patch!).
        //    - untouched absent key MUST revert to None (omitted from Patch, NOT Deleted!).
        //    - pre key MUST revert to v0.
        ov.save();
        ov.put(b"base_keep", b"dirty");
        ov.delete(b"base_mod");
        ov.put(b"ephemeral", b"gone");
        ov.delete(b"ephemeral_del");
        ov.put(b"pre", b"v1");
        assert_eq!(ov.get(b"base_keep").unwrap(), Some(b"dirty".to_vec()));
        assert_eq!(ov.get(b"base_mod").unwrap(), None);
        assert_eq!(ov.get(b"pre").unwrap(), Some(b"v1".to_vec()));

        ov.reset();
        // Second reset() MUST be a strict no-op!
        ov.reset();

        assert_eq!(ov.get(b"base_keep").unwrap(), Some(b"b0".to_vec()));
        assert_eq!(ov.get(b"base_mod").unwrap(), Some(b"b1".to_vec()));
        assert_eq!(ov.get(b"ephemeral").unwrap(), None);
        assert_eq!(ov.get(b"pre").unwrap(), Some(b"v0".to_vec()));

        let patch = ov.into_sorted_patch();
        let entries: Vec<_> = patch.iter().collect();
        assert_eq!(entries, vec![(b"pre".as_slice(), Some(b"v0".as_slice()))]);
        assert_eq!(ov.stream_changes_hash(), patch.hash());

        // 3. Explicit delete on absent key outside rolled-back checkpoint MUST emit 0x00 in Patch!
        ov.delete(b"absent_key");
        let patch2 = ov.into_sorted_patch();
        let entries2: Vec<_> = patch2.iter().collect();
        assert_eq!(
            entries2,
            vec![
                (b"absent_key".as_slice(), None),
                (b"pre".as_slice(), Some(b"v0".as_slice())),
            ]
        );
        assert_eq!(ov.stream_changes_hash(), patch2.hash());

        // 4. done() commits checkpoint so a subsequent reset() is a strict no-op.
        ov.save();
        ov.put(b"kept", b"yes");
        ov.done();
        ov.reset();
        assert_eq!(ov.get(b"kept").unwrap(), Some(b"yes".to_vec()));
    }

    #[test]
    fn overlay_inverted_range_returns_empty_without_panicking() {
        let mut ov = FlatOverlay::for_nom(StateView::Empty);
        ov.put(b"a", b"1");
        ov.put(b"m", b"2");
        ov.put(b"z", b"3");

        let eq_range: Vec<_> = ov
            .range(b"m", b"m")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(eq_range.is_empty());

        let inv_range: Vec<_> = ov
            .range(b"z", b"a")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(inv_range.is_empty());
    }

    #[test]
    fn prop_overlay_matches_reference_model_forward_reverse_and_changes_hash() {
        check_prop("flat_overlay_reference_equivalence", |g| {
            let mem = MemEngine::new();
            let mut base_map: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
            let key_pool: Vec<Vec<u8>> = (0u8..12)
                .map(|i| vec![if i < 6 { 0x03 } else { 0x04 }, i])
                .collect();

            let mut wb = WriteBatch::new();
            for k in &key_pool {
                if g.bool() {
                    let v = g.bytes(0..=16);
                    base_map.insert(k.clone(), v.clone());
                    wb.put(TableId::NomState, k.clone(), v);
                }
            }
            if !wb.is_empty() {
                mem.commit_batch(wb).unwrap();
            }
            let snap = mem.snapshot().unwrap();
            let mut ov = FlatOverlay::for_nom(StateView::Snapshot(&*snap));

            // Reference overlay model: BTreeMap<key, Option<val>> (absent in map = untouched!).
            let mut ref_ov: BTreeMap<Vec<u8>, Option<Vec<u8>>> = BTreeMap::new();
            let mut saved_ref: Option<BTreeMap<Vec<u8>, Option<Vec<u8>>>> = None;

            let steps = g.range_usize(1..=40);
            for _ in 0..steps {
                match g.range_usize(0..=5) {
                    0 => {
                        let k = &key_pool[g.choose_index(key_pool.len())];
                        let v = g.bytes(0..=16);
                        ov.put(k, &v);
                        ref_ov.insert(k.clone(), Some(v));
                    }
                    1 => {
                        let k = &key_pool[g.choose_index(key_pool.len())];
                        ov.delete(k);
                        ref_ov.insert(k.clone(), None);
                    }
                    2 => {
                        ov.save();
                        saved_ref = Some(ref_ov.clone());
                    }
                    3 => {
                        ov.reset();
                        if let Some(prev) = saved_ref.take() {
                            ref_ov = prev;
                        }
                    }
                    4 => {
                        ov.done();
                        saved_ref = None;
                    }
                    _ => {
                        // Verify point reads match model.
                        for k in &key_pool {
                            let expected = match ref_ov.get(k) {
                                Some(Some(v)) => Some(v.clone()),
                                Some(None) => None,
                                None => base_map.get(k).cloned(),
                            };
                            prop_assert_eq!(ov.get(k).unwrap(), expected);
                        }
                    }
                }
            }

            // Verify exact Patch, streaming ChangesHash, forward prefix_iter, and reverse_prefix_iter!
            let mut expected_patch = Patch::new();
            for (k, opt_v) in &ref_ov {
                match opt_v {
                    Some(v) => expected_patch.put(k, v),
                    None => expected_patch.delete(k),
                }
            }
            let got_patch = ov.into_sorted_patch();
            prop_assert_eq!(got_patch.dump(), expected_patch.dump());
            prop_assert_eq!(ov.stream_changes_hash(), expected_patch.hash());

            // Check merged visible view for prefixes &[], &[0x03], &[0x04].
            let mut visible = base_map.clone();
            for (k, opt_v) in &ref_ov {
                match opt_v {
                    Some(v) => {
                        visible.insert(k.clone(), v.clone());
                    }
                    None => {
                        visible.remove(k);
                    }
                }
            }
            for prefix in [&[][..], &[0x03][..], &[0x04][..]] {
                let expected_fwd: Vec<(Vec<u8>, Vec<u8>)> = visible
                    .iter()
                    .filter(|(k, _)| k.starts_with(prefix))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let got_fwd: Vec<_> = ov
                    .prefix_iter(prefix)
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                prop_assert_eq!(got_fwd, expected_fwd);

                let expected_rev: Vec<_> = expected_fwd.into_iter().rev().collect();
                let got_rev: Vec<_> = ov
                    .reverse_prefix_iter(prefix)
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                prop_assert_eq!(got_rev, expected_rev);
            }
            // With the index of the sorted keys and without it.
            for unsorted in [false, true] {
                if unsorted {
                    let value = g.bytes(0..=2);
                    ov.put(&[0x03, 0x02], &value);
                    visible.insert(vec![0x03, 0x02], value);
                }
                for _ in 0..4 {
                    let mut bound = || match g.range_usize(0..=3) {
                        0 => Vec::new(),
                        1 => vec![0x04],
                        _ => key_pool[g.choose_index(key_pool.len())].clone(),
                    };
                    let (start, end) = (bound(), bound());
                    let limit = *g.one_of(&[0, 1, 2, 5, usize::MAX]);
                    let expected: Vec<_> = visible
                        .iter()
                        .filter(|(k, _)| **k >= start && (end.is_empty() || **k < end))
                        .take(limit)
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    let got = KvRead::read_range(&ov, &start, &end, limit).unwrap();
                    prop_assert_eq!(got, expected);
                }
            }

            // Pooled clear() reuse check.
            ov.clear();
            prop_assert_eq!(ov.active_len(), 0);
            prop_assert!(ov.into_sorted_patch().is_empty());
            Ok(())
        });
    }

    #[test]
    fn overlay_kv_read_write_trait_crud_and_bidirectional_prefix_iter() {
        use zenon_common::storage::{KvRead, KvWrite};

        let mem = MemEngine::new();
        let mut wb = WriteBatch::new();
        wb.put(TableId::NomState, b"p:1".to_vec(), b"base1".to_vec());
        wb.put(TableId::NomState, b"p:2".to_vec(), b"base2".to_vec());
        wb.put(TableId::NomState, b"q:1".to_vec(), b"other".to_vec());
        wb.put(TableId::NomState, vec![0xFF, 0x01], b"ff1".to_vec());
        mem.commit_batch(wb).unwrap();

        let snap = mem.snapshot().unwrap();
        let mut ov = FlatOverlay::for_nom(StateView::Snapshot(&*snap));

        // Exercise KvWrite & KvRead polymorphically through `&mut dyn KvWrite` / `&dyn KvRead`.
        {
            let w: &mut dyn KvWrite = &mut ov;
            w.put(b"p:3", b"new3").unwrap();
            w.put(b"p:1", b"over1").unwrap();
            w.delete(b"p:2").unwrap();
            w.put(&[0xFF, 0x02], b"ff2").unwrap();
        }
        // Save + mutate + reset on an untouched key must still fall through via KvRead.
        ov.save();
        {
            let w: &mut dyn KvWrite = &mut ov;
            w.put(b"q:1", b"temp").unwrap();
        }
        ov.reset();

        // Test both while `sorted_dirty == true` AND after `ensure_sorted()` (sorted fast path).
        for pass in 0..2 {
            let r: &dyn KvRead = &ov;
            assert_eq!(r.get(b"p:1").unwrap().as_deref(), Some(b"over1".as_slice()));
            assert_eq!(r.get(b"p:2").unwrap(), None);
            assert!(!r.has(b"p:2").unwrap());
            assert!(r.has(b"p:3").unwrap());
            assert_eq!(r.get(b"q:1").unwrap().as_deref(), Some(b"other".as_slice()));

            let fwd: Vec<_> = r
                .iter_prefix(b"p:")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                fwd,
                vec![
                    (b"p:1".to_vec(), b"over1".to_vec()),
                    (b"p:3".to_vec(), b"new3".to_vec()),
                ],
                "pass {pass} forward prefix"
            );
            let rev: Vec<_> = r
                .iter_prefix(b"p:")
                .unwrap()
                .rev()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                rev,
                vec![
                    (b"p:3".to_vec(), b"new3".to_vec()),
                    (b"p:1".to_vec(), b"over1".to_vec()),
                ],
                "pass {pass} reverse prefix"
            );
            let ff: Vec<_> = r
                .iter_prefix(&[0xFF])
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                ff,
                vec![
                    (vec![0xFF, 0x01], b"ff1".to_vec()),
                    (vec![0xFF, 0x02], b"ff2".to_vec()),
                ]
            );
            let all: Vec<_> = r
                .iter_prefix(b"")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(all.len(), 5);

            // Force sorted_dirty = false for second pass.
            let _ = ov.stream_changes_hash();
        }
    }
}
