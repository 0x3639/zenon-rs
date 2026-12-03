//! Zero-`unsafe` striped `AtomicView<T>` replacing `arc-swap`.
//!
//! Readers hash onto one of 16 cache-line-padded `RwLock<Arc<T>>` stripes using a
//! thread-local index (eliminating cross-core reader cache-line bouncing), while
//! infrequent writers serialize on `write_mu` and update all 16 stripes in sequence.
//!
//! **Visibility semantics:** Each individual reader observes strictly monotonic updates
//! on its assigned stripe, and all 16 stripes converge to the exact same `Arc<T>` once
//! `store`/`swap`/`rcu_update` returns. While a write is mid-loop across stripes, two
//! readers assigned to different stripes may briefly observe the old vs. new snapshot
//! (eventual cross-stripe visibility, not simultaneous cross-stripe linearizability).

#![forbid(unsafe_code)]

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::sync::{Mutex, RwLock};

const STRIPE_COUNT: usize = 16;

static NEXT_STRIPE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static THREAD_STRIPE: usize = NEXT_STRIPE.fetch_add(1, Ordering::Relaxed) & (STRIPE_COUNT - 1);
}

#[repr(align(64))]
struct PaddedSlot<T>(RwLock<Arc<T>>);

/// Read-mostly atomic `Arc<T>` snapshot holder with zero `unsafe` code.
pub struct AtomicView<T> {
    stripes: [PaddedSlot<T>; STRIPE_COUNT],
    write_mu: Mutex<()>,
}

impl<T> AtomicView<T> {
    /// Creates a new `AtomicView` initialized to `initial`.
    pub fn new(initial: Arc<T>) -> Self {
        let stripes = std::array::from_fn(|_| PaddedSlot(RwLock::new(Arc::clone(&initial))));
        Self {
            stripes,
            write_mu: Mutex::new(()),
        }
    }

    /// Loads a cheap `Arc<T>` clone from this thread's assigned cache-line stripe.
    #[inline]
    pub fn load(&self) -> Arc<T> {
        let idx = THREAD_STRIPE.with(|&i| i);
        Arc::clone(&self.stripes[idx].0.read())
    }

    /// Publishes `next` across all 16 stripes under the serialized writer lock.
    ///
    /// Concurrent writers serialize on `write_mu` so all stripes always converge to the
    /// exact same `Arc<T>` upon return. Readers on different stripes may observe the new
    /// snapshot at slightly different instants while the stripe loop is in progress.
    pub fn store(&self, next: Arc<T>) {
        let _w = self.write_mu.lock();
        for slot in &self.stripes {
            *slot.0.write() = Arc::clone(&next);
        }
    }

    /// Replaces the stored `Arc<T>` with `next` and returns the previous value.
    pub fn swap(&self, next: Arc<T>) -> Arc<T> {
        let _w = self.write_mu.lock();
        let prev = {
            let mut g = self.stripes[0].0.write();
            std::mem::replace(&mut *g, Arc::clone(&next))
        };
        for slot in &self.stripes[1..] {
            *slot.0.write() = Arc::clone(&next);
        }
        prev
    }

    /// Computes a replacement snapshot under the serialized writer lock and publishes it.
    pub fn rcu_update<F>(&self, f: F) -> Arc<T>
    where
        F: FnOnce(&Arc<T>) -> Arc<T>,
    {
        let _w = self.write_mu.lock();
        let current = Arc::clone(&self.stripes[0].0.read());
        let next = f(&current);
        for slot in &self.stripes {
            *slot.0.write() = Arc::clone(&next);
        }
        next
    }
}

impl<T: Default> Default for AtomicView<T> {
    fn default() -> Self {
        Self::new(Arc::new(T::default()))
    }
}

impl<T: fmt::Debug> fmt::Debug for AtomicView<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AtomicView")
            .field("value", &*self.load())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn load_store_swap_and_rcu_update() {
        let view = AtomicView::new(Arc::new(1u64));
        assert_eq!(*view.load(), 1);

        view.store(Arc::new(42));
        assert_eq!(*view.load(), 42);

        let prev = view.swap(Arc::new(99));
        assert_eq!(*prev, 42);
        assert_eq!(*view.load(), 99);

        let next = view.rcu_update(|cur| Arc::new(**cur + 1));
        assert_eq!(*next, 100);
        assert_eq!(*view.load(), 100);
    }

    #[test]
    fn concurrent_readers_observe_monotonic_updates_across_stripes() {
        let view = Arc::new(AtomicView::new(Arc::new(0u64)));
        let done = Arc::new(AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..8 {
            let v = Arc::clone(&view);
            let d = Arc::clone(&done);
            readers.push(std::thread::spawn(move || {
                let mut last = 0u64;
                while !d.load(Ordering::Acquire) {
                    let cur = *v.load();
                    assert!(cur >= last, "non-monotonic read: {cur} < {last}");
                    last = cur;
                }
                assert_eq!(*v.load(), 500);
            }));
        }

        for i in 1..=500u64 {
            view.store(Arc::new(i));
        }
        done.store(true, Ordering::Release);
        for r in readers {
            r.join().unwrap();
        }
    }
}
