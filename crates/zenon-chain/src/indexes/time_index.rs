//! O(log N) in-RAM paged momentum timestamp index (`TimestampIndex`, rank `L6`).
//!
//! Replaces `MomentumStore::get_momentum_before_time` disk `MomentumProto` binary searches
//! (~15–24 DB reads) with a contiguous 1-based paged array (`65,536` timestamps/page, each as the
//! seconds since the first one of its page) searched in RAM via `partition_point` (~40 ns). It
//! holds the whole chain, so what a momentum takes in it counts: four bytes. A start takes the full
//! pages from a file and reads only the momentums after them.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use zenon_common::logs::targets;
use zenon_common::sync::{lock_rank, RwLock};
use zenon_common::types::{Hash, HashHeight};
use zenon_common::zwarn;
use zenon_nom::Momentum;
use zenon_store::{FrontierView, PinnedStagedView, StoreError};

use super::time_file::{encode, TimestampFile};
use crate::error::ChainError;

/// Number of timestamps stored per heap-allocated page (`65,536 * 4B = 256 KiB`).
pub const TIMESTAMP_PAGE_SIZE: usize = 65_536;

/// Converts `t` to signed Unix nanoseconds (`< 0` for pre-1970 timestamps), matching Go's
/// `t.UnixNano()` without `i64` range overflow.
#[inline]
#[must_use]
pub fn system_time_to_unix_nanos(t: SystemTime) -> i128 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i128) * 1_000_000_000 + (d.subsec_nanos() as i128),
        Err(err) => {
            let d = err.duration();
            -((d.as_secs() as i128) * 1_000_000_000 + (d.subsec_nanos() as i128))
        }
    }
}

/// The timestamps of [`TIMESTAMP_PAGE_SIZE`] consecutive momentums.
pub(super) struct TimePage {
    /// Timestamp of the first one.
    pub(super) first: u64,
    /// Seconds from `first` to each of them.
    pub(super) since_first: Box<[u32; TIMESTAMP_PAGE_SIZE]>,
}

impl TimePage {
    pub(super) fn starting_at(first: u64) -> Self {
        Self {
            first,
            // Directly on the heap via Vec to avoid placing a 256 KiB array on the thread stack.
            since_first: vec![0; TIMESTAMP_PAGE_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("TIMESTAMP_PAGE_SIZE matches allocated slice length"),
        }
    }
}

struct TimePages {
    pages: Vec<TimePage>,
    /// Number of indexed momentums (`1..=len`; height `h` is at 0-based index `h - 1`).
    len: u64,
    /// Exact canonical `(hash, height)` of the indexed frontier (`HashHeight::ZERO` when empty).
    frontier_id: HashHeight,
}

impl TimePages {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            len: 0,
            frontier_id: HashHeight::ZERO,
        }
    }

    #[inline]
    fn get_idx(&self, idx: u64) -> u64 {
        let i = idx as usize;
        let page = &self.pages[i / TIMESTAMP_PAGE_SIZE];
        page.first + u64::from(page.since_first[i % TIMESTAMP_PAGE_SIZE])
    }

    fn push_next(&mut self, id: HashHeight, timestamp_unix: u64) -> Result<(), ChainError> {
        let expected = self.len.saturating_add(1);
        if id.height != expected {
            return Err(ChainError::Other(format!(
                "TimestampIndex: expected contiguous height {expected}, got {}",
                id.height
            )));
        }
        if self.len > 0 {
            let prev = self.get_idx(self.len - 1);
            if timestamp_unix < prev {
                return Err(ChainError::Other(format!(
                    "chain: momentum timestamp decreases below previous height: height {} ts={timestamp_unix} < prev ts={prev}",
                    id.height
                )));
            }
        }
        let idx = (id.height - 1) as usize;
        let page_idx = idx / TIMESTAMP_PAGE_SIZE;
        if page_idx == self.pages.len() {
            self.pages.push(TimePage::starting_at(timestamp_unix));
        }
        let page = &mut self.pages[page_idx];
        // The timestamps of a chain rise and end with the present, so this takes a page of 136
        // years.
        page.since_first[idx % TIMESTAMP_PAGE_SIZE] = u32::try_from(timestamp_unix - page.first)
            .map_err(|_| {
                ChainError::Other(format!(
                    "TimestampIndex: height {} ts={timestamp_unix} is too far from ts={} of the \
                     same page",
                    id.height, page.first
                ))
            })?;
        self.len = id.height;
        self.frontier_id = id;
        Ok(())
    }

    /// Appends a full page that ends with the momentum `last`.
    fn push_page(&mut self, page: TimePage, last: Hash) {
        self.pages.push(page);
        self.len += TIMESTAMP_PAGE_SIZE as u64;
        self.frontier_id = HashHeight::new(last, self.len);
    }

    /// The number of the last page and what the file has of it, if the page is full.
    fn full_page(&self) -> Option<(u64, Vec<u8>)> {
        let page = self.pages.last()?;
        let is_full = self.len.is_multiple_of(TIMESTAMP_PAGE_SIZE as u64);
        is_full.then(|| {
            let number = self.pages.len() as u64 - 1;
            (number, encode(page, self.frontier_id.hash))
        })
    }

    fn truncate_to_id(&mut self, target_id: HashHeight) {
        if target_id.height > self.len {
            return;
        }
        self.len = target_id.height;
        self.frontier_id = if target_id.height == 0 {
            HashHeight::ZERO
        } else {
            target_id
        };
        let keep_pages = (target_id.height as usize).div_ceil(TIMESTAMP_PAGE_SIZE);
        self.pages.truncate(keep_pages);
    }

    fn height_before_unix_nanos(&self, target_nanos: i128) -> Option<u64> {
        if self.len == 0 || target_nanos <= 0 {
            return None;
        }
        // Momentum `ts: u64` satisfies `(ts as i128) * 10^9 < target_nanos` iff
        // `u128::from(ts) < cutoff_sec`, where `cutoff_sec = ((target_nanos - 1) / 10^9) + 1`.
        let cutoff_sec = ((target_nanos - 1) / 1_000_000_000) as u128 + 1;

        let mut lo = 0u64;
        let mut hi = self.len;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if u128::from(self.get_idx(mid)) < cutoff_sec {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        // `lo` is the 0-based index of the first momentum >= target (also the 1-based height of
        // the last momentum strictly < target when `lo > 0`).
        (lo > 0).then_some(lo)
    }
}

/// Paged append-only momentum timestamp index protected by an `L6` leaf [`RwLock`].
pub struct TimestampIndex {
    inner: RwLock<TimePages>,
    file: Option<TimestampFile>,
}

impl Default for TimestampIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl TimestampIndex {
    /// Creates an empty [`TimestampIndex`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: RwLock::with_rank(TimePages::new(), lock_rank::L6),
            file: None,
        }
    }

    /// Creates an empty [`TimestampIndex`] that keeps its full pages in a file in `dir`, for the
    /// next bootstrap. It works without that file, too.
    #[must_use]
    pub fn with_file_in(dir: &Path) -> Self {
        Self {
            file: Some(TimestampFile::in_dir(dir)),
            ..Self::new()
        }
    }

    /// Returns the number of indexed momentums (equal to the highest indexed height).
    #[inline]
    #[must_use]
    pub fn len(&self) -> u64 {
        self.inner.read().len
    }

    /// Returns `true` if no momentums are indexed.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.read().len == 0
    }

    /// Returns the exact canonical `(hash, height)` currently reflected by this index.
    #[inline]
    #[must_use]
    pub fn frontier_id(&self) -> HashHeight {
        self.inner.read().frontier_id
    }

    /// Returns the current indexed frontier height (`0` when empty).
    #[inline]
    #[must_use]
    pub fn frontier_height(&self) -> u64 {
        self.len()
    }

    /// Appends momentum `height`'s Unix-second timestamp (`height` must equal `len() + 1`).
    ///
    /// # Panics
    /// Panics if `height != self.len() + 1` (use [`Self::try_push`] or [`Self::push_with_hash`]
    /// for fallible append).
    pub fn push(&self, height: u64, timestamp_unix: u64) {
        self.try_push(height, timestamp_unix)
            .expect("TimestampIndex::push called out of order");
    }

    /// Fallible counterpart of [`Self::push`] returning [`ChainError`] if `height != len() + 1`.
    pub fn try_push(&self, height: u64, timestamp_unix: u64) -> Result<(), ChainError> {
        self.push_with_hash(HashHeight::new(Hash::ZERO, height), timestamp_unix)
    }

    /// Appends momentum `id`'s Unix-second timestamp (`id.height` must equal `len() + 1`),
    /// atomically recording exact canonical `frontier_id = id` under the same `L6` write lock.
    pub fn push_with_hash(&self, id: HashHeight, timestamp_unix: u64) -> Result<(), ChainError> {
        let mut inner = self.inner.write();
        inner.push_next(id, timestamp_unix)?;
        let full_page = self.file.as_ref().and_then(|_| inner.full_page());
        drop(inner);
        self.save(full_page);
        Ok(())
    }

    fn save(&self, full_page: Option<(u64, Vec<u8>)>) {
        let (Some(file), Some((number, page))) = (&self.file, full_page) else {
            return;
        };
        if let Err(err) = file.write(number, &page) {
            zwarn!(
                target: targets::CHAIN,
                reason = %err,
                file = %file.path().display(),
                "failed to store momentum timestamps, the next start has to read them again"
            );
        }
    }

    /// Truncates the index down to `target_height` (no-op if `target_height >= len()`),
    /// releasing any fully unused trailing pages.
    pub fn truncate(&self, target_height: u64) {
        let mut guard = self.inner.write();
        if target_height >= guard.len {
            return;
        }
        guard.truncate_to_id(HashHeight::new(Hash::ZERO, target_height));
    }

    /// Truncates the index down to exact canonical `target_id` (no-op if `target_id.height > len()`),
    /// atomically restoring `frontier_id = target_id` and releasing any unused trailing pages.
    pub fn truncate_to_id(&self, target_id: HashHeight) {
        self.inner.write().truncate_to_id(target_id);
    }

    /// Returns the indexed Unix-second timestamp at 1-based `height`, or `None` if out of range.
    #[inline]
    #[must_use]
    pub fn timestamp_at(&self, height: u64) -> Option<u64> {
        let guard = self.inner.read();
        if height == 0 || height > guard.len {
            return None;
        }
        Some(guard.get_idx(height - 1))
    }

    /// Returns the highest canonical height `h` whose momentum timestamp satisfies
    /// `(timestamp_unix as i128) * 1_000_000_000 < system_time_to_unix_nanos(target)`.
    #[inline]
    #[must_use]
    pub fn height_before_time(&self, target: SystemTime) -> Option<u64> {
        self.height_before_unix_nanos(system_time_to_unix_nanos(target))
    }

    /// Atomically verifies `frontier_id == expected` and computes the highest height strictly
    /// before `target` under the **exact same `L6` read lock**, preventing ABA sibling-reorg bleed.
    ///
    /// Returns:
    /// - `None` if the index's canonical `(hash, height)` does not equal `expected`.
    /// - `Some(opt_height)` if `frontier_id == expected` (`opt_height` is `None` when no momentum
    ///   strictly precedes `target`).
    #[inline]
    #[must_use]
    pub fn height_before_time_if_frontier(
        &self,
        expected: HashHeight,
        target: SystemTime,
    ) -> Option<Option<u64>> {
        let target_nanos = system_time_to_unix_nanos(target);
        let guard = self.inner.read();
        if guard.frontier_id != expected {
            return None;
        }
        Some(guard.height_before_unix_nanos(target_nanos))
    }

    /// Exact Unix-nanosecond counterpart of [`Self::height_before_time`].
    #[inline]
    #[must_use]
    pub fn height_before_unix_nanos(&self, target_nanos: i128) -> Option<u64> {
        self.inner.read().height_before_unix_nanos(target_nanos)
    }

    /// The timestamps of `1..=height`: whole pages from the file as far as they belong to this
    /// chain, and the others out of the momentums that `read` has.
    fn read_chain(
        &self,
        height: u64,
        read: impl Fn(u64) -> Result<Option<Vec<u8>>, StoreError>,
    ) -> Result<TimePages, ChainError> {
        let momentum_at = |h| {
            let bytes = read(h)?.ok_or_else(|| {
                ChainError::Other(format!(
                    "TimestampIndex bootstrap: missing momentum at height {h}"
                ))
            })?;
            Ok::<_, ChainError>(Momentum::deserialize(&bytes)?)
        };
        let page_size = TIMESTAMP_PAGE_SIZE as u64;
        let mut fresh = TimePages::new();
        while fresh.len < height {
            let page_end = fresh.len + page_size;
            if let Some(file) = self
                .file
                .as_ref()
                .filter(|_| fresh.len.is_multiple_of(page_size) && page_end <= height)
            {
                let last = momentum_at(page_end)?.hash;
                if let Some(page) = file.read(fresh.pages.len() as u64, last) {
                    fresh.push_page(page, last);
                    continue;
                }
            }
            let momentum = momentum_at(fresh.len + 1)?;
            fresh.push_next(momentum.identifier(), momentum.timestamp_unix)?;
            if self.file.is_some() {
                self.save(fresh.full_page());
            }
        }
        Ok(fresh)
    }

    /// [`Self::read_chain`] of a chain that ends with `frontier_id`, and swaps the table in.
    fn bootstrap_to(
        &self,
        frontier_id: HashHeight,
        read: impl Fn(u64) -> Result<Option<Vec<u8>>, StoreError>,
    ) -> Result<(), ChainError> {
        let mut fresh = self.read_chain(frontier_id.height, read)?;
        if frontier_id.height > 0 && fresh.frontier_id != frontier_id {
            return Err(ChainError::Other(format!(
                "TimestampIndex bootstrap: tip momentum {:?} does not match expected {frontier_id:?}",
                fresh.frontier_id
            )));
        }
        fresh.frontier_id = if frontier_id.height == 0 {
            HashHeight::ZERO
        } else {
            frontier_id
        };
        *self.inner.write() = fresh;
        Ok(())
    }

    /// Bootstraps `1..=frontier_height` from the file and `view`'s `HeightLog` without holding the
    /// `L6` lock during disk I/O, then atomically swaps the table in (recording the actual momentum
    /// `HashHeight` read at `frontier_height`).
    pub fn bootstrap_from_view(
        &self,
        view: &FrontierView,
        frontier_height: u64,
    ) -> Result<(), ChainError> {
        let fresh = self.read_chain(frontier_height, |h| view.read_momentum(h))?;
        *self.inner.write() = fresh;
        Ok(())
    }

    /// Bootstraps `1..=frontier_id.height` from the file and `view`'s `HeightLog` without holding
    /// the `L6` lock during disk I/O, verifying the tip momentum matches exact `frontier_id`.
    pub fn bootstrap_from_view_id(
        &self,
        view: &FrontierView,
        frontier_id: HashHeight,
    ) -> Result<(), ChainError> {
        self.bootstrap_to(frontier_id, |h| view.read_momentum(h))
    }

    /// Bootstraps `1..=frontier_id.height` from the file and a pinned staged view (reading
    /// `B_staging -> B_frozen -> FrontierView` without requiring a synchronous `drain()`).
    pub fn bootstrap_from_pinned_id(
        &self,
        view: &PinnedStagedView,
        frontier_id: HashHeight,
    ) -> Result<(), ChainError> {
        self.bootstrap_to(frontier_id, |h| view.read_momentum(h))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::indexes::test_util::TestStore;
    use crate::indexes::time_file::PAGE_BYTES;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_common::types::{Hash, HashHeight};
    use zenon_store::{MomentumCommitInput, Patch};
    use zenon_testkit::{check_prop, prop_assert_eq};

    use super::*;

    fn unix_time(secs: u64, nanos: u32) -> SystemTime {
        UNIX_EPOCH + Duration::new(secs, nanos)
    }

    #[test]
    fn empty_pre_epoch_subsecond_exact_and_duplicates() {
        let idx = TimestampIndex::new();
        assert!(idx.is_empty());
        assert_eq!(idx.timestamp_at(0), None);
        assert_eq!(idx.timestamp_at(1), None);
        assert_eq!(idx.height_before_time(unix_time(1_000, 0)), None);

        // Push timestamps with duplicates and height-1 = 100s:
        // h1=100, h2=110, h3=110, h4=110, h5=120.
        let ts_list = [100u64, 110, 110, 110, 120];
        for (i, &ts) in ts_list.iter().enumerate() {
            idx.push((i + 1) as u64, ts);
        }
        assert_eq!(idx.len(), 5);
        // A decreasing timestamp would break the binary search, so it is refused unchanged
        // (go-zenon-v1 `ErrTimestampNotMonotonic`).
        assert_eq!(
            idx.try_push(6, 119).unwrap_err().to_string(),
            "chain: momentum timestamp decreases below previous height: height 6 ts=119 < prev ts=120"
        );
        assert_eq!(idx.len(), 5);
        assert_eq!(idx.timestamp_at(0), None);
        assert_eq!(idx.timestamp_at(1), Some(100));
        assert_eq!(idx.timestamp_at(5), Some(120));
        assert_eq!(idx.timestamp_at(6), None);

        // Pre-epoch negative SystemTime (< 1970) and exact UNIX_EPOCH -> None.
        let pre_epoch = UNIX_EPOCH - Duration::new(50, 500_000_000);
        assert!(system_time_to_unix_nanos(pre_epoch) < 0);
        assert_eq!(idx.height_before_time(pre_epoch), None);
        assert_eq!(idx.height_before_time(UNIX_EPOCH), None);

        // At/before genesis (100.0s) -> None; +1ns / +500ms after genesis -> Some(1).
        assert_eq!(idx.height_before_time(unix_time(99, 999_999_999)), None);
        assert_eq!(idx.height_before_time(unix_time(100, 0)), None);
        assert_eq!(idx.height_before_time(unix_time(100, 1)), Some(1));
        assert_eq!(idx.height_before_time(unix_time(100, 500_000_000)), Some(1));

        // Exact second boundary on duplicate plateau (110.0s -> h1; 110.5s -> h4!).
        assert_eq!(idx.height_before_time(unix_time(110, 0)), Some(1));
        assert_eq!(idx.height_before_time(unix_time(110, 500_000_000)), Some(4));
        assert_eq!(idx.height_before_time(unix_time(119, 999_999_999)), Some(4));
        assert_eq!(idx.height_before_time(unix_time(120, 0)), Some(4));
        assert_eq!(idx.height_before_time(unix_time(120, 1)), Some(5));
        assert_eq!(idx.height_before_time(unix_time(999, 0)), Some(5));

        // Truncate reorg down to height 2 and re-push divergent fork timestamp.
        idx.truncate(2);
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.timestamp_at(3), None);
        assert_eq!(idx.height_before_time(unix_time(110, 500_000_000)), Some(2));
        idx.push(3, 115);
        assert_eq!(idx.timestamp_at(3), Some(115));
        assert_eq!(idx.height_before_time(unix_time(115, 0)), Some(2));
        assert_eq!(idx.height_before_time(unix_time(115, 1)), Some(3));
    }

    #[test]
    fn multi_page_boundary_and_truncate_reclaims_pages() {
        let idx = TimestampIndex::new();
        let total = (TIMESTAMP_PAGE_SIZE as u64) + 5;
        for h in 1..=total {
            idx.push(h, h * 10);
        }
        assert_eq!(idx.len(), total);
        assert_eq!(
            idx.timestamp_at(TIMESTAMP_PAGE_SIZE as u64),
            Some((TIMESTAMP_PAGE_SIZE as u64) * 10)
        );
        assert_eq!(idx.timestamp_at(total), Some(total * 10));
        assert_eq!(
            idx.height_before_time(unix_time((TIMESTAMP_PAGE_SIZE as u64) * 10, 500_000_000)),
            Some(TIMESTAMP_PAGE_SIZE as u64)
        );
        assert_eq!(
            idx.height_before_time(unix_time(total * 10, 0)),
            Some(total - 1)
        );

        idx.truncate(10);
        assert_eq!(idx.len(), 10);
        assert_eq!(idx.inner.read().pages.len(), 1);
    }

    /// The index holds every momentum of the chain and nothing limits it, so a momentum takes four
    /// bytes. Each page counts from its own start, which a rollback into the page before moves.
    #[test]
    fn a_momentum_takes_four_bytes() {
        let page = TIMESTAMP_PAGE_SIZE as u64;
        let idx = TimestampIndex::new();
        let pages = || {
            let inner = idx.inner.read();
            let bytes = inner.pages.iter().map(|p| size_of_val(&*p.since_first));
            (inner.pages.len(), bytes.sum::<usize>())
        };
        // The first page ends as far from its start as it can.
        for h in 1..page {
            idx.push(h, 1_000 + h);
        }
        let last = 1_001 + u64::from(u32::MAX);
        let refused = idx.try_push(page, last + 1).unwrap_err().to_string();
        assert!(refused.contains("too far"), "{refused}");
        assert_eq!((idx.len(), pages().0), (page - 1, 1));
        idx.push(page, last);
        assert_eq!(pages(), (1, 4 * TIMESTAMP_PAGE_SIZE));

        idx.push(page + 1, last + 7);
        idx.push(page + 2, last + 19);
        assert_eq!(pages(), (2, 8 * TIMESTAMP_PAGE_SIZE));
        let at = |heights: [u64; 4]| heights.map(|h| idx.timestamp_at(h));
        let around = [page - 1, page, page + 1, page + 2];
        let want = [1_000 + page - 1, last, last + 7, last + 19];
        assert_eq!(at(around), want.map(Some));
        assert_eq!(idx.height_before_time(unix_time(last + 7, 0)), Some(page));
        assert_eq!(
            idx.height_before_time(unix_time(last + 8, 0)),
            Some(page + 1)
        );

        idx.truncate(page);
        idx.push(page + 1, last + 100);
        assert_eq!(idx.timestamp_at(page + 1), Some(last + 100));
        assert_eq!(idx.timestamp_at(page), Some(last));
    }

    const PAGE: u64 = TIMESTAMP_PAGE_SIZE as u64;

    /// The chain `branch`, which has the first `PAGE + 10` momentums in common with the others.
    fn momentum_of(branch: u8, height: u64) -> Momentum {
        let branch = if height > PAGE + 10 { branch } else { 0 };
        let mut hash = [branch; 32];
        hash[..8].copy_from_slice(&height.to_le_bytes());
        Momentum {
            version: 1,
            height,
            hash: Hash(hash),
            timestamp_unix: 1_700_000_000 + height * (10 + u64::from(branch)),
            ..Default::default()
        }
    }

    /// An index that has started on the first `height` momentums of `branch`, and how many of them
    /// it has read for that.
    fn started(idx: TimestampIndex, branch: u8, height: u64) -> (TimestampIndex, u64) {
        let reads = std::cell::Cell::new(0);
        idx.bootstrap_to(momentum_of(branch, height).identifier(), |h| {
            reads.set(reads.get() + 1);
            Ok(Some(momentum_of(branch, h).serialize().unwrap()))
        })
        .unwrap();
        assert_eq!(idx.frontier_id(), momentum_of(branch, height).identifier());
        for h in 1..=height {
            assert_eq!(
                idx.timestamp_at(h),
                Some(momentum_of(branch, h).timestamp_unix)
            );
        }
        (idx, reads.get())
    }

    fn push(idx: &TimestampIndex, branch: u8, heights: std::ops::RangeInclusive<u64>) {
        for momentum in heights.map(|h| momentum_of(branch, h)) {
            idx.push_with_hash(momentum.identifier(), momentum.timestamp_unix)
                .unwrap();
        }
    }

    /// The momentums are 17 GiB of history on Alphanet, so a start reads the last one of each full
    /// page, and those after the last full page.
    #[test]
    fn a_start_reads_only_what_the_file_does_not_have() {
        let dir = ScratchDir::new("zenon-timestamps").unwrap();
        let file = dir.path().join("timestamps.dat");
        let with_file = || TimestampIndex::with_file_in(dir.path());
        let top = 2 * PAGE + 3;

        // As in the first sync.
        let synced = with_file();
        push(&synced, 1, 1..=PAGE - 1);
        assert!(!file.exists());
        push(&synced, 1, PAGE..=top);
        let written = std::fs::read(&file).unwrap();
        assert_eq!(written.len(), 2 * PAGE_BYTES);
        let (idx, reads) = started(with_file(), 1, top);
        assert_eq!(reads, 2 + 3);
        // It goes on from there.
        push(&idx, 1, top + 1..=3 * PAGE);
        assert_eq!(started(with_file(), 1, 3 * PAGE).1, 3);
        assert_eq!(started(with_file(), 1, 3 * PAGE - 1).1, 2 + PAGE - 1);

        // The first start of a version that has the file.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(started(with_file(), 1, top).1, 2 + top);
        assert_eq!(std::fs::read(&file).unwrap(), written);

        // Nothing depends on the file.
        assert_eq!(started(TimestampIndex::new(), 1, top).1, top);
        let nowhere = TimestampIndex::with_file_in(&dir.path().join("nowhere"));
        push(&started(nowhere, 1, PAGE - 1).0, 1, PAGE..=PAGE + 1);
    }

    #[test]
    fn a_page_that_is_damaged_or_of_another_branch_is_made_again() {
        let dir = ScratchDir::new("zenon-timestamps-pages").unwrap();
        let file = dir.path().join("timestamps.dat");
        let with_file = || TimestampIndex::with_file_in(dir.path());
        let top = 2 * PAGE + 3;
        push(&with_file(), 1, 1..=top);
        let written = std::fs::read(&file).unwrap();

        // In the first page and in the second: the hash, the first timestamp, the last one, the sum.
        for at in [0, 32, 2 * PAGE_BYTES - 5, 2 * PAGE_BYTES - 1] {
            let mut damaged = written.clone();
            damaged[at] ^= 1;
            std::fs::write(&file, damaged).unwrap();
            assert_eq!(started(with_file(), 1, top).1, 2 + PAGE + 3, "byte {at}");
            assert_eq!(std::fs::read(&file).unwrap(), written);
        }
        // A crash while the second page was written.
        std::fs::write(&file, &written[..PAGE_BYTES + 100]).unwrap();
        assert_eq!(started(with_file(), 1, top).1, 2 + PAGE + 3);
        assert_eq!(std::fs::read(&file).unwrap(), written);

        // A first page that could not be written, and one that is not of this chain. The second one
        // stays.
        std::fs::remove_file(&file).unwrap();
        let idx = started(TimestampIndex::new(), 1, PAGE).0;
        push(
            &TimestampIndex {
                file: with_file().file,
                ..idx
            },
            1,
            PAGE + 1..=top,
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            [&[0; PAGE_BYTES], &written[PAGE_BYTES..]].concat()
        );
        for first_page in [&[0; PAGE_BYTES], &written[PAGE_BYTES..]] {
            std::fs::write(&file, [first_page, &written[PAGE_BYTES..]].concat()).unwrap();
            assert_eq!(started(with_file(), 1, top).1, 2 + PAGE + 3);
            assert_eq!(std::fs::read(&file).unwrap(), written);
        }

        // A rollback into the second page. What the file has is of the old branch until the page is
        // full again.
        let (idx, _) = started(with_file(), 1, top);
        idx.truncate_to_id(momentum_of(1, PAGE + 20).identifier());
        idx.truncate_to_id(momentum_of(1, PAGE + 10).identifier());
        push(&idx, 2, PAGE + 11..=2 * PAGE - 1);
        assert_eq!(std::fs::read(&file).unwrap(), written);
        push(&idx, 2, 2 * PAGE..=top);
        assert_eq!(started(with_file(), 2, top).1, 2 + 3);
        assert_eq!(started(with_file(), 1, top).1, 2 + PAGE + 3);
        assert_eq!(std::fs::read(&file).unwrap(), written);
    }

    #[test]
    fn bootstrap_from_view_reads_height_log_momentums() {
        let mut ts = TestStore::open();
        let store = &mut ts.store;

        for h in 1..=6u64 {
            let m = Momentum {
                version: 1,
                height: h,
                timestamp_unix: 1_700_000_000 + h * 10,
                hash: Hash::new(&h.to_be_bytes()),
                ..Default::default()
            };
            store
                .stage_momentum(MomentumCommitInput::nom_only(
                    HashHeight::new(m.hash, h),
                    m.serialize().unwrap(),
                    Patch::new(),
                ))
                .unwrap();
            store.drain().unwrap();
        }

        let idx = TimestampIndex::new();
        idx.bootstrap_from_view(&store.frontier_view(), 6).unwrap();
        assert_eq!(idx.len(), 6);
        assert_eq!(idx.timestamp_at(1), Some(1_700_000_010));
        assert_eq!(idx.timestamp_at(6), Some(1_700_000_060));
        assert_eq!(idx.height_before_time(unix_time(1_700_000_035, 0)), Some(3));
    }

    #[test]
    fn prop_timestamp_index_matches_linear_scan() {
        check_prop("prop_timestamp_index_matches_linear_scan", |g| {
            let n = g.range_u64(0..=32) as usize;
            let idx = TimestampIndex::new();
            let mut ts = Vec::with_capacity(n);
            let mut cur = g.range_u64(0..=20);
            for h in 1..=(n as u64) {
                cur = cur.saturating_add(g.range_u64(0..=5));
                ts.push(cur);
                idx.push(h, cur);
            }
            for _ in 0..8 {
                let target_nanos = match g.range_u64(0..=3) {
                    0 => -(g.range_u64(1..=100) as i128),
                    1 => 0,
                    2 => (g.range_u64(0..=200) as i128) * 1_000_000_000,
                    _ => {
                        (g.range_u64(0..=200) as i128) * 1_000_000_000
                            + (g.range_u64(1..=999_999_999) as i128)
                    }
                };
                let expected = ts
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, &t)| (t as i128) * 1_000_000_000 < target_nanos)
                    .map(|(i, _)| (i + 1) as u64);
                prop_assert_eq!(idx.height_before_unix_nanos(target_nanos), expected);
            }
            Ok(())
        });
    }

    #[test]
    fn height_before_time_if_frontier_rejects_sibling_hash_and_tracks_truncate_id() {
        let idx = TimestampIndex::new();
        assert_eq!(idx.frontier_id(), HashHeight::ZERO);

        let hh1 = HashHeight::new(Hash::new(b"ts-h1"), 1);
        let hh2_a = HashHeight::new(Hash::new(b"ts-h2-branch-a"), 2);
        let hh2_b = HashHeight::new(Hash::new(b"ts-h2-branch-b"), 2);

        idx.push_with_hash(hh1, 100).unwrap();
        idx.push_with_hash(hh2_a, 110).unwrap();

        assert_eq!(idx.frontier_id(), hh2_a);
        assert_eq!(
            idx.height_before_time_if_frontier(hh2_a, unix_time(115, 0)),
            Some(Some(2))
        );
        assert_eq!(
            idx.height_before_time_if_frontier(hh2_a, unix_time(100, 0)),
            Some(None)
        );
        // Same height with different hash MUST return None (no ABA bleed).
        assert_eq!(
            idx.height_before_time_if_frontier(hh2_b, unix_time(115, 0)),
            None
        );
        assert_eq!(
            idx.height_before_time_if_frontier(hh1, unix_time(115, 0)),
            None
        );

        // Truncate to hh1 restores exact hh1; re-push sibling hh2_b with different timestamp.
        idx.truncate_to_id(hh1);
        assert_eq!(idx.frontier_id(), hh1);
        assert_eq!(
            idx.height_before_time_if_frontier(hh1, unix_time(105, 0)),
            Some(Some(1))
        );

        idx.push_with_hash(hh2_b, 120).unwrap();
        assert_eq!(idx.frontier_id(), hh2_b);
        assert_eq!(
            idx.height_before_time_if_frontier(hh2_a, unix_time(115, 0)),
            None
        );
        assert_eq!(
            idx.height_before_time_if_frontier(hh2_b, unix_time(115, 0)),
            Some(Some(1))
        );
        assert_eq!(
            idx.height_before_time_if_frontier(hh2_b, unix_time(125, 0)),
            Some(Some(2))
        );
    }
}
