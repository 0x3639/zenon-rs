//! Max-priority queue: 1:1 port of `gopkg.in/karalabe/cookiejar.v2/collections/prque`
//! (`prque.go` + `sstack.go`) driven by Go's `container/heap`.
//!
//! The pop order — including the order in which equal-priority items come out —
//! is part of downloader/fetcher behaviour, so this reproduces Go's exact
//! `heap.Push` (append + sift-up) and `heap.Pop` (swap root with last, sift-down
//! over `n-1`, remove last) with `Less(i, j) = priority[i] > priority[j]`.
//! The blocked storage of `sstack` is an allocation detail with no effect on
//! ordering, so a flat `Vec` is used.

/// A max-priority queue keyed by `f32` priorities (`prque.Prque`).
#[derive(Debug, Clone)]
pub struct Prque<T> {
    cont: Vec<(T, f32)>,
}

impl<T> Default for Prque<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Prque<T> {
    /// Creates an empty priority queue (`prque.New`).
    pub fn new() -> Self {
        Self { cont: Vec::new() }
    }

    #[inline]
    fn less(&self, i: usize, j: usize) -> bool {
        self.cont[i].1 > self.cont[j].1
    }

    /// Go `container/heap.up`.
    fn up(&mut self, mut j: usize) {
        while j > 0 {
            let i = (j - 1) / 2;
            if !self.less(j, i) {
                break;
            }
            self.cont.swap(i, j);
            j = i;
        }
    }

    /// Go `container/heap.down`.
    fn down(&mut self, i0: usize, n: usize) -> bool {
        let mut i = i0;
        loop {
            let j1 = 2 * i + 1;
            if j1 >= n {
                break;
            }
            let mut j = j1;
            let j2 = j1 + 1;
            if j2 < n && self.less(j2, j1) {
                j = j2;
            }
            if !self.less(j, i) {
                break;
            }
            self.cont.swap(i, j);
            i = j;
        }
        i > i0
    }

    /// Pushes `data` with `priority` (`Prque.Push`).
    pub fn push(&mut self, data: T, priority: f32) {
        self.cont.push((data, priority));
        let n = self.cont.len();
        self.up(n - 1);
    }

    /// Pops the highest-priority item and its priority (`Prque.Pop`).
    ///
    /// Returns `None` on an empty queue (Go panics; callers always check
    /// `Empty()` first).
    pub fn pop(&mut self) -> Option<(T, f32)> {
        if self.cont.is_empty() {
            return None;
        }
        let n = self.cont.len() - 1;
        self.cont.swap(0, n);
        self.down(0, n);
        self.cont.pop()
    }

    /// Pops the highest-priority item (`Prque.PopItem`).
    pub fn pop_item(&mut self) -> Option<T> {
        self.pop().map(|(v, _)| v)
    }

    /// Reports whether the queue is empty (`Prque.Empty`).
    pub fn empty(&self) -> bool {
        self.cont.is_empty()
    }

    /// Number of queued items (`Prque.Size`).
    pub fn size(&self) -> usize {
        self.cont.len()
    }

    /// Clears the queue (`Prque.Reset`).
    pub fn reset(&mut self) {
        self.cont = Vec::new();
    }

    /// Peeks the highest-priority item without removing it.
    pub fn peek(&self) -> Option<(&T, f32)> {
        self.cont.first().map(|(v, p)| (v, *p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of `prque_test.go` `TestPrque`: random priorities pop in
    /// non-increasing order and every pushed value comes back.
    #[test]
    fn prque_pops_in_priority_order() {
        let size = 16 * 4096;
        let mut queue = Prque::new();
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut prio = Vec::with_capacity(size);
        for i in 0..size {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let p = (state >> 40) as f32;
            prio.push(p);
            queue.push(i, p);
        }
        assert_eq!(queue.size(), size);
        let mut last = f32::INFINITY;
        let mut seen = vec![false; size];
        while !queue.empty() {
            let (v, p) = queue.pop().unwrap();
            assert!(p <= last, "priority order violated");
            assert_eq!(prio[v], p);
            assert!(!seen[v]);
            seen[v] = true;
            last = p;
        }
        assert!(seen.into_iter().all(|s| s));
    }

    /// Port of `prque_test.go` `TestReset`.
    #[test]
    fn prque_reset() {
        let mut queue = Prque::new();
        for i in 0..100 {
            queue.push(i, i as f32);
        }
        queue.reset();
        assert!(queue.empty());
        assert_eq!(queue.size(), 0);
        assert!(queue.pop().is_none());
    }

    /// Ties pop in Go `container/heap` order (not insertion order): a
    /// deterministic trace computed from the Go algorithm by hand.
    #[test]
    fn prque_tie_order_matches_go_heap() {
        let mut queue = Prque::new();
        for i in 0..5 {
            queue.push(i, 1.0);
        }
        // All equal: up() never swaps, so storage is [0,1,2,3,4].
        // Pop: swap(0,4) -> [4,1,2,3,0], down never swaps on ties, pop 0.
        // Pop: swap(0,3) -> [3,1,2,4] -> pop 4; [3,1,2] -> [2,1,3] pop 3;
        // [2,1] -> [1,2] pop 2; pop 1.
        let order: Vec<i32> = std::iter::from_fn(|| queue.pop_item()).collect();
        assert_eq!(order, vec![0, 4, 3, 2, 1]);
    }

    #[test]
    fn prque_negative_priorities_lowest_number_first() {
        // Fetcher/downloader push `-float32(height)` to pop lowest height first.
        let mut queue = Prque::new();
        for h in [5u64, 1, 3, 2, 4] {
            queue.push(h, -(h as f32));
        }
        let order: Vec<u64> = std::iter::from_fn(|| queue.pop_item()).collect();
        assert_eq!(order, vec![1, 2, 3, 4, 5]);
    }
}
