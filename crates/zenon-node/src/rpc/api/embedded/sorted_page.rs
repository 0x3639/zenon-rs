//! One page of a list that is sorted otherwise than it is stored, without holding the list
//! (go-zenon-v1 `internal/rpc/bridge_scan.go`, `selectSortedPage`).

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::rpc::server::{RpcCallError, RpcContext};

/// How many entries are held at once on the way to a page (`defaultBridgeListWindowCap`).
pub(super) const MAX_HELD: usize = 4096;

/// The places in a list that are on a page.
#[derive(Clone, Copy, Debug)]
pub(super) struct PageWindow {
    start: u64,
    end: u64,
}

impl PageWindow {
    pub(super) fn new(page_index: u32, page_size: u32) -> Self {
        let start = u64::from(page_index) * u64::from(page_size);
        Self {
            start,
            end: start + u64::from(page_size),
        }
    }

    pub(super) fn contains(&self, position: usize) -> bool {
        (self.start..self.end).contains(&(position as u64))
    }

    fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

struct Entry<K, V> {
    key: K,
    value: Option<V>,
}

impl<K: Ord, V> Ord for Entry<K, V> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key.cmp(&other.key)
    }
}

impl<K: Ord, V> PartialOrd for Entry<K, V> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<K: Ord, V> PartialEq for Entry<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl<K: Ord, V> Eq for Entry<K, V> {}

/// One walk along the stored entries.
pub(super) struct Walk<K, V> {
    /// The first entries behind `behind`, `limit` at most. The last of them is on top.
    held: BinaryHeap<Entry<K, V>>,
    limit: u64,
    /// The last entry of those that earlier walks have been through.
    behind: Option<K>,
    /// How many entries there are, once the first walk is over.
    count: usize,
    is_first: bool,
    /// This walk ends with the entries of the page. On the others only the keys matter.
    takes_page: bool,
}

impl<K: Ord, V> Walk<K, V> {
    /// Whether this is the walk on which every entry is counted, and so has to be read as a whole.
    pub(super) fn is_first(&self) -> bool {
        self.is_first
    }

    /// Whether an entry with this key makes no difference to this walk, whatever else is in it.
    pub(super) fn passes_by(&self, key: &K) -> bool {
        !self.is_first && !self.wants(key)
    }

    fn wants(&self, key: &K) -> bool {
        if self.behind.as_ref().is_some_and(|behind| key <= behind) {
            return false;
        }
        (self.held.len() as u64) < self.limit || self.held.peek().is_some_and(|top| *key < top.key)
    }

    /// Adds an entry of the list. Its value is only made if it may be on the page.
    pub(super) fn add(&mut self, key: K, value: impl FnOnce() -> V) {
        self.count += usize::from(self.is_first);
        if !self.wants(&key) {
            return;
        }
        if self.held.len() as u64 == self.limit {
            self.held.pop();
        }
        let value = self.takes_page.then(value);
        self.held.push(Entry { key, value });
    }

    /// Goes behind the entries held, and returns how many that were.
    fn advance(&mut self) -> usize {
        let held = std::mem::take(&mut self.held);
        let passed = held.len();
        if let Some(last) = held.into_iter().max() {
            self.behind = Some(last.key);
        }
        passed
    }

    fn into_values(self) -> impl Iterator<Item = V> {
        let held = self.held.into_sorted_vec().into_iter();
        held.filter_map(|entry| entry.value)
    }
}

/// The entries on the page `window` of the list sorted by key, and the length of the list.
///
/// `walk` goes along all entries and adds those of the list, the same ones each time, no two with
/// the same key. The first walk counts them, and has the page already if that ends within the
/// first `max_held` of the list. For a page further back, each walk takes the next `max_held`
/// entries, until one takes the page. So no more than `max_held` entries or one page are ever
/// held. Whether `call` goes on is looked at after each walk.
pub(super) fn select_page<K: Ord, V>(
    call: &RpcContext,
    window: PageWindow,
    max_held: usize,
    mut walk: impl FnMut(&mut Walk<K, V>) -> Result<(), RpcCallError>,
) -> Result<(Vec<V>, usize), RpcCallError> {
    let max_held = max_held as u64;
    let on_first = window.is_empty() || window.end <= max_held;
    let mut state = Walk {
        held: BinaryHeap::new(),
        limit: match (window.is_empty(), on_first) {
            (true, _) => 0,
            (false, true) => window.end,
            (false, false) => window.start.min(max_held),
        },
        behind: None,
        count: 0,
        is_first: true,
        takes_page: on_first,
    };
    let mut run = |state: &mut Walk<K, V>| {
        walk(state)?;
        state.is_first = false;
        call.check()
    };
    run(&mut state)?;
    let count = state.count;
    if window.is_empty() || window.start >= count as u64 {
        return Ok((Vec::new(), count));
    }
    if on_first {
        let page = state.into_values().skip(window.start as usize);
        return Ok((page.collect(), count));
    }

    let mut before = state.advance() as u64;
    while before < window.start {
        state.limit = (window.start - before).min(max_held);
        run(&mut state)?;
        let passed = state.advance();
        if passed == 0 {
            // Cannot happen: all walks are along the same snapshot. It must not go on forever.
            return Err(RpcCallError::default_code(
                "bridge list scan: storage changed between passes",
            ));
        }
        before += passed as u64;
    }
    state.limit = window.end.min(count as u64) - window.start;
    state.takes_page = true;
    run(&mut state)?;
    Ok((state.into_values().collect(), count))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    struct Selected {
        page: Result<(Vec<u32>, usize), String>,
        walks: usize,
        /// The most entries held at once.
        held: usize,
    }

    /// Selects a page of `list`, whose entries are their own keys and values. `after` is called at
    /// the end of each walk with its number.
    fn select(
        call: &RpcContext,
        list: &[u32],
        (page_index, page_size): (u32, u32),
        max_held: usize,
        after: impl Fn(usize),
    ) -> Selected {
        let (walks, held) = (Cell::new(0), Cell::new(0));
        let window = PageWindow::new(page_index, page_size);
        let page = select_page(call, window, max_held, |walk| {
            walks.set(walks.get() + 1);
            for &entry in list {
                call.check()?;
                walk.add(entry, || entry);
                held.set(held.get().max(walk.held.len()));
            }
            after(walks.get());
            Ok(())
        });
        Selected {
            page: page.map_err(|err| err.message()),
            walks: walks.get(),
            held: held.get(),
        }
    }

    /// How many walks a page takes (`lup194WantPasses`).
    fn walks_for(len: usize, (page_index, page_size): (u32, u32), max_held: usize) -> usize {
        let start = u64::from(page_index) * u64::from(page_size);
        let end = start + u64::from(page_size);
        if page_size == 0 || start >= len as u64 || end <= max_held as u64 {
            return 1;
        }
        1 + (start as usize).div_ceil(max_held).max(1)
    }

    /// The numbers below `len`, out of order.
    fn shuffled(len: usize) -> Vec<u32> {
        // 7919 is a prime.
        (0..len).map(|i| (i * 7919 % len) as u32).collect()
    }

    /// Port of Go `TestLUP194SelectSortedPageMatchesSortThenPaginate` and
    /// `TestLUP194PageWindowMatchesPaginateSlice`.
    #[test]
    fn a_page_is_the_one_of_the_sorted_list() {
        let mut far = 0;
        for len in (0..=20).chain([57, 89]) {
            let list = shuffled(len);
            for max_held in [1, 2, 3, 4, 5, 7, 16, MAX_HELD] {
                for size in [0, 1, 2, 3, 4, 5, 8, 13, 64, 1024, u32::MAX] {
                    for index in [0, 1, 2, 3, 5, 11, 29, 1_000_000, u32::MAX] {
                        let page = (index, size);
                        let what = format!("{page:?} of {len}, {max_held} held");
                        let start = (u64::from(index) * u64::from(size)).min(len as u64) as usize;
                        let end = len.min(start + size as usize);
                        let want: Vec<u32> = (start as u32..end as u32).collect();
                        let got = select(&RpcContext::default(), &list, page, max_held, |_| ());
                        assert_eq!(got.page, Ok((want, len)), "{what}");
                        assert_eq!(got.walks, walks_for(len, page, max_held), "{what}");
                        assert!(got.held <= max_held.max(size as usize), "{what}");
                        assert!(size > 0 || got.held == 0, "{what}");
                        far += usize::from(got.walks > 2);

                        let window = PageWindow::new(index, size);
                        let on_page = (0..len).filter(|&place| window.contains(place));
                        assert_eq!(
                            on_page.collect::<Vec<_>>(),
                            (start..end).collect::<Vec<_>>()
                        );
                    }
                }
            }
        }
        assert!(far > 0, "no page was far enough back");
    }

    /// Port of Go `TestLUP194SelectSortedPageRetentionIndependentOfPageIndex`.
    #[test]
    fn a_page_far_back_takes_no_more_memory() {
        let len = MAX_HELD * 2 + 1500;
        let list = shuffled(len);
        for (page, walks) in [
            ((1_000_000, 1024), 1),
            ((u32::MAX, 1024), 1),
            ((3, 1024), 1),
            ((4, 1024), 2),
            ((4, 1000), 2),
            ((8, 1024), 3),
            ((9, 1000), 4),
            ((9, 1024), 4),
        ] {
            let got = select(&RpcContext::default(), &list, page, MAX_HELD, |_| ());
            let start = page.0 as usize * page.1 as usize;
            let want: Vec<u32> = (start..len.min(start + page.1 as usize))
                .map(|place| place as u32)
                .collect();
            assert_eq!(got.page, Ok((want, len)), "{page:?}");
            assert_eq!(got.walks, walks, "{page:?}");
            assert!(got.held <= MAX_HELD, "{page:?}: {}", got.held);
        }
    }

    /// Port of Go `TestLUP194SelectSortedPageCancelledAfterLastItem`.
    #[test]
    fn a_call_that_ends_with_a_walk_gets_no_page() {
        let list: Vec<u32> = (0..40).rev().collect();
        for (max_held, page) in [
            (MAX_HELD, (0, 10)),
            (MAX_HELD, (100, 10)),
            (MAX_HELD, (0, 0)),
            (3, (5, 4)),
            (4, (1, 4)),
            (2, (0, 5)),
            (5, (1_000_000, 1024)),
        ] {
            let all = select(&RpcContext::default(), &list, page, max_held, |_| ());
            assert!(all.page.is_ok());
            for last in 1..=all.walks {
                let call = RpcContext::default();
                let end = |walk| {
                    if walk == last {
                        call.cancel.cancel();
                    }
                };
                let got = select(&call, &list, page, max_held, end);
                assert_eq!(got.page, Err("context canceled".to_owned()));
                assert_eq!(got.walks, last, "{page:?}, {max_held} held");
            }
        }
        let call = RpcContext::default();
        call.cancel.cancel();
        assert!(select(&call, &[], (0, 10), MAX_HELD, |_| ()).page.is_err());
    }

    /// Port of Go `TestLUP194SelectSortedPageUnstableScanFails`.
    #[test]
    fn a_list_that_disappears_does_not_go_on_forever() {
        let walks = Cell::new(0);
        let window = PageWindow::new(3, 4);
        let page = select_page(&RpcContext::default(), window, 2, |walk| {
            walks.set(walks.get() + 1);
            if walk.is_first() {
                (0..20).for_each(|entry| walk.add(entry, || entry));
            }
            Ok(())
        });
        assert_eq!(
            page.unwrap_err().message(),
            "bridge list scan: storage changed between passes"
        );
        assert_eq!(walks.get(), 2);
    }

    /// What is on no page is neither made nor looked into.
    #[test]
    fn only_entries_that_may_be_on_the_page_are_made() {
        let made = RefCell::new(Vec::new());
        let passed_by = RefCell::new(Vec::new());
        let page = select_page(
            &RpcContext::default(),
            PageWindow::new(2, 3),
            4,
            |walk: &mut Walk<u32, u32>| {
                let mut passed = 0;
                for entry in 0..20 {
                    if walk.passes_by(&entry) {
                        passed += 1;
                        continue;
                    }
                    walk.add(entry, || {
                        made.borrow_mut().push(entry);
                        entry
                    });
                }
                passed_by.borrow_mut().push(passed);
                Ok(())
            },
        );
        assert_eq!(page.unwrap(), (vec![6, 7, 8], 20));
        assert_eq!(made.into_inner(), [6, 7, 8]);
        // Held are 0 to 3, 4 and 5, and the page.
        assert_eq!(passed_by.into_inner(), [0, 18, 17]);
    }
}
