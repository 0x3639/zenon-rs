//! Contiguous slab-indexed LRU cache with zero per-insert node heap allocations.
//!
//! Replaces the `lru` crate with a flat `Vec<Option<Node<K, V>>>` doubly-linked list
//! indexed by `u32` handles + `HashMap<K, u32, S>`. Defaults to `RandomState` (SipHash)
//! for C6 hash-flooding safety on network-reachable caches; internal trusted-key caches
//! may pass a custom `BuildHasher` via [`LruMap::with_hasher`].

#![forbid(unsafe_code)]

use std::borrow::Borrow;
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash};

const NONE: u32 = u32::MAX;

struct Node<K, V> {
    key: K,
    val: V,
    prev: u32,
    next: u32,
}

/// Bounded least-recently-used map backed by a contiguous index-linked slab.
pub struct LruMap<K, V, S = RandomState> {
    cap: usize,
    nodes: Vec<Option<Node<K, V>>>,
    free: Vec<u32>,
    index: HashMap<K, u32, S>,
    head: u32, // Most recently used
    tail: u32, // Least recently used
}

impl<K, V> LruMap<K, V, RandomState>
where
    K: Eq + Hash + Clone,
{
    /// Creates a new `LruMap` holding at most `cap` entries using SipHash `RandomState`.
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self::with_hasher(cap, RandomState::new())
    }
}

impl<K, V, S> LruMap<K, V, S>
where
    K: Eq + Hash + Clone,
    S: BuildHasher,
{
    /// Creates a new `LruMap` with an explicit capacity and `BuildHasher`.
    #[must_use]
    pub fn with_hasher(cap: usize, hasher: S) -> Self {
        assert!(
            cap < (NONE as usize),
            "LruMap capacity must be strictly less than u32::MAX"
        );
        let prealloc = cap.min(1024);
        Self {
            cap,
            nodes: Vec::with_capacity(prealloc),
            free: Vec::new(),
            index: HashMap::with_capacity_and_hasher(prealloc, hasher),
            head: NONE,
            tail: NONE,
        }
    }

    /// Creates a new `LruMap` that allocates at once what it needs for `cap` entries, and nothing
    /// more later: `cap` nodes, `cap` places in the free list, and an index with room for twice as
    /// many entries. An index that is never more than half full gets rid of what removed entries
    /// leave behind without growing.
    #[must_use]
    pub fn with_all_slots(cap: usize, hasher: S) -> Self {
        assert!(
            cap < (NONE as usize),
            "LruMap capacity must be strictly less than u32::MAX"
        );
        Self {
            cap,
            nodes: Vec::with_capacity(cap),
            free: Vec::with_capacity(cap),
            index: HashMap::with_capacity_and_hasher(2 * cap, hasher),
            head: NONE,
            tail: NONE,
        }
    }

    /// At most what [`Self::with_all_slots`] allocates for `cap` entries.
    #[must_use]
    pub const fn bytes_for_slots(cap: usize) -> usize {
        if cap == 0 {
            return 0;
        }
        // The index keeps an eighth of its buckets free. Each has a control byte, and 16 follow.
        let buckets = (2 * cap * 8).div_ceil(7).next_power_of_two();
        cap * (size_of::<Option<Node<K, V>>>() + size_of::<u32>())
            + buckets * (size_of::<(K, u32)>() + 1)
            + 16
    }

    /// Returns the maximum entry capacity.
    #[inline]
    #[must_use]
    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Returns the current number of entries.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// Returns `true` if the cache contains no entries.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Returns `true` if `key` is present without updating recency.
    #[inline]
    pub fn contains<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.index.contains_key(key)
    }

    /// Looks up `key` without modifying recency order.
    #[inline]
    pub fn peek<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let &slot = self.index.get(key)?;
        self.nodes[slot as usize].as_ref().map(|n| &n.val)
    }

    /// Looks up `key` and promotes it to most-recently-used.
    pub fn get<Q>(&mut self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let &slot = self.index.get(key)?;
        self.move_to_front(slot);
        self.nodes[slot as usize].as_ref().map(|n| &n.val)
    }

    /// Mutably looks up `key` and promotes it to most-recently-used.
    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let &slot = self.index.get(key)?;
        self.move_to_front(slot);
        self.nodes[slot as usize].as_mut().map(|n| &mut n.val)
    }

    /// Inserts `(key, value)` as most-recently-used, returning the previous value if `key`
    /// already existed (evicting the LRU entry silently if full).
    pub fn put(&mut self, key: K, value: V) -> Option<V> {
        if self.cap == 0 {
            return None;
        }
        if let Some(&slot) = self.index.get(&key) {
            self.move_to_front(slot);
            let node = self.nodes[slot as usize].as_mut().expect("valid slot");
            return Some(std::mem::replace(&mut node.val, value));
        }
        if self.index.len() >= self.cap {
            let _ = self.pop_lru();
        }
        self.insert_new_front(key, value);
        None
    }

    /// Inserts `(key, value)` as most-recently-used, returning either the replaced `(K, old_V)`
    /// or the evicted LRU `(K, V)` when at capacity (matching `lru::LruCache::push`).
    pub fn push(&mut self, key: K, value: V) -> Option<(K, V)> {
        if self.cap == 0 {
            return Some((key, value));
        }
        if let Some(&slot) = self.index.get(&key) {
            self.move_to_front(slot);
            let node = self.nodes[slot as usize].as_mut().expect("valid slot");
            let old_val = std::mem::replace(&mut node.val, value);
            let old_key = std::mem::replace(&mut node.key, key);
            return Some((old_key, old_val));
        }
        let evicted = if self.index.len() >= self.cap {
            self.pop_lru()
        } else {
            None
        };
        self.insert_new_front(key, value);
        evicted
    }

    /// Removes `key` from the cache and returns its value.
    pub fn pop<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let slot = self.index.remove(key)?;
        self.unlink(slot);
        let node = self.nodes[slot as usize].take().expect("valid slot");
        self.free.push(slot);
        Some(node.val)
    }

    /// Evicts and returns the least-recently-used `(K, V)` entry.
    pub fn pop_lru(&mut self) -> Option<(K, V)> {
        if self.tail == NONE {
            return None;
        }
        let slot = self.tail;
        self.unlink(slot);
        let node = self.nodes[slot as usize].take().expect("valid tail slot");
        self.index.remove(&node.key);
        self.free.push(slot);
        Some((node.key, node.val))
    }

    /// Removes all entries while retaining allocated slab capacity.
    pub fn clear(&mut self) {
        self.index.clear();
        self.nodes.clear();
        self.free.clear();
        self.head = NONE;
        self.tail = NONE;
    }

    /// Iterates over entries from most-recently-used to least-recently-used.
    pub fn iter(&self) -> LruIter<'_, K, V> {
        LruIter {
            nodes: &self.nodes,
            cur: self.head,
        }
    }

    fn insert_new_front(&mut self, key: K, val: V) {
        let slot = if let Some(reused) = self.free.pop() {
            self.nodes[reused as usize] = Some(Node {
                key: key.clone(),
                val,
                prev: NONE,
                next: self.head,
            });
            reused
        } else {
            let idx = self.nodes.len() as u32;
            self.nodes.push(Some(Node {
                key: key.clone(),
                val,
                prev: NONE,
                next: self.head,
            }));
            idx
        };

        if self.head != NONE {
            self.nodes[self.head as usize]
                .as_mut()
                .expect("valid head")
                .prev = slot;
        } else {
            self.tail = slot;
        }
        self.head = slot;
        self.index.insert(key, slot);
    }

    fn unlink(&mut self, slot: u32) {
        let (prev, next) = {
            let n = self.nodes[slot as usize].as_ref().expect("valid slot");
            (n.prev, n.next)
        };
        if prev != NONE {
            self.nodes[prev as usize].as_mut().expect("valid prev").next = next;
        } else {
            self.head = next;
        }
        if next != NONE {
            self.nodes[next as usize].as_mut().expect("valid next").prev = prev;
        } else {
            self.tail = prev;
        }
        if let Some(n) = self.nodes[slot as usize].as_mut() {
            n.prev = NONE;
            n.next = NONE;
        }
    }

    fn move_to_front(&mut self, slot: u32) {
        if self.head == slot {
            return;
        }
        self.unlink(slot);
        let old_head = self.head;
        {
            let n = self.nodes[slot as usize].as_mut().expect("valid slot");
            n.prev = NONE;
            n.next = old_head;
        }
        if old_head != NONE {
            self.nodes[old_head as usize]
                .as_mut()
                .expect("valid head")
                .prev = slot;
        } else {
            self.tail = slot;
        }
        self.head = slot;
    }
}

/// Iterator over [`LruMap`] entries in MRU -> LRU order.
pub struct LruIter<'a, K, V> {
    nodes: &'a [Option<Node<K, V>>],
    cur: u32,
}

impl<'a, K, V> Iterator for LruIter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.cur == NONE {
            return None;
        }
        let node = self.nodes[self.cur as usize].as_ref()?;
        self.cur = node.next;
        Some((&node.key, &node.val))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Entries that come and go make neither the slab nor the index grow.
    #[test]
    fn all_slots_are_allocated_at_once() {
        for cap in [1usize, 2, 7, 100, 896, 1_000] {
            let mut lru: LruMap<u64, u64> = LruMap::with_all_slots(cap, RandomState::new());
            let (nodes, index) = (lru.nodes.capacity(), lru.index.capacity());
            assert_eq!(nodes, cap);
            for i in 0..20 * cap as u64 {
                assert_eq!(lru.push(i, i).is_some(), i >= cap as u64);
                if i % 3 == 0 {
                    lru.pop(&(i - i / 2));
                    lru.push(i - i / 2, 0);
                }
                assert!(lru.len() <= cap);
                assert!(lru.index.capacity() <= index);
            }
            assert_eq!(lru.nodes.capacity(), nodes);
            assert!(lru.free.capacity() <= cap);
            let buckets = (index + 1).next_power_of_two();
            let least = cap * (size_of::<Option<Node<u64, u64>>>() + 4) + buckets * 17;
            let counted = LruMap::<u64, u64>::bytes_for_slots(cap);
            assert!(counted >= least, "{cap}: {counted} for {least}");
            assert!(counted < 2 * least, "{cap}: {counted} for {least}");
        }
    }

    #[test]
    fn basic_lru_eviction_and_recency() {
        let mut lru = LruMap::new(3);
        assert_eq!(lru.push("a", 1), None);
        assert_eq!(lru.push("b", 2), None);
        assert_eq!(lru.push("c", 3), None);
        // Access "a" so "b" becomes LRU.
        assert_eq!(lru.get(&"a"), Some(&1));
        assert_eq!(lru.peek(&"b"), Some(&2)); // peek does not promote "b"
        assert_eq!(lru.push("d", 4), Some(("b", 2)));
        assert!(!lru.contains(&"b"));

        let order: Vec<_> = lru.iter().map(|(&k, &v)| (k, v)).collect();
        assert_eq!(order, vec![("d", 4), ("a", 1), ("c", 3)]);

        assert_eq!(lru.pop(&"a"), Some(1));
        assert_eq!(lru.pop_lru(), Some(("c", 3)));
        assert_eq!(lru.pop_lru(), Some(("d", 4)));
        assert_eq!(lru.pop_lru(), None);
        assert!(lru.is_empty());
    }

    #[test]
    fn slab_never_grows_past_capacity_under_churn() {
        let mut lru = LruMap::new(16);
        for i in 0..10_000u64 {
            let _ = lru.push(i, i * 2);
            if i % 7 == 0 {
                let _ = lru.pop(&i);
            }
        }
        assert!(lru.nodes.len() <= 16);
        assert!(lru.len() <= 16);
    }

    #[test]
    fn property_lru_matches_reference_model() {
        use zenon_testkit::{check_prop_with, prop_assert_eq, PropConfig};

        check_prop_with(
            "lru_matches_vec_model",
            PropConfig::with_seed(0x0102_0304).cases(128),
            |g| {
                let cap = g.range_usize(1..=8);
                let mut lru = LruMap::new(cap);
                // Reference model: Vec<(u8, u16)> ordered MRU (index 0) .. LRU (end).
                let mut model: Vec<(u8, u16)> = Vec::new();
                let ops = g.vec_of(0..=40, |g| {
                    (g.range_u64(0..=4), g.range_u64(0..=11) as u8, g.u16())
                });

                for (op, k, v) in ops {
                    match op {
                        0 => {
                            let got = lru.push(k, v);
                            let expected =
                                if let Some(pos) = model.iter().position(|(mk, _)| *mk == k) {
                                    let old = model.remove(pos);
                                    model.insert(0, (k, v));
                                    Some(old)
                                } else {
                                    let ev = if model.len() == cap {
                                        model.pop()
                                    } else {
                                        None
                                    };
                                    model.insert(0, (k, v));
                                    ev
                                };
                            prop_assert_eq!(got, expected);
                        }
                        1 => {
                            let got = lru.get(&k).copied();
                            let expected =
                                if let Some(pos) = model.iter().position(|(mk, _)| *mk == k) {
                                    let pair = model.remove(pos);
                                    model.insert(0, pair);
                                    Some(pair.1)
                                } else {
                                    None
                                };
                            prop_assert_eq!(got, expected);
                        }
                        2 => {
                            let got = lru.peek(&k).copied();
                            let expected = model.iter().find(|(mk, _)| *mk == k).map(|p| p.1);
                            prop_assert_eq!(got, expected);
                        }
                        3 => {
                            let got = lru.pop(&k);
                            let expected = model
                                .iter()
                                .position(|(mk, _)| *mk == k)
                                .map(|p| model.remove(p).1);
                            prop_assert_eq!(got, expected);
                        }
                        _ => {
                            let got = lru.pop_lru();
                            let expected = model.pop();
                            prop_assert_eq!(got, expected);
                        }
                    }
                    let got_order: Vec<(u8, u16)> = lru.iter().map(|(&kk, &vv)| (kk, vv)).collect();
                    prop_assert_eq!(got_order, model);
                }
                Ok(())
            },
        );
    }
}
