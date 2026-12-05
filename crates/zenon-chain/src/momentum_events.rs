//! Momentum event hub (`chain/momentum_events.go`).
//!
//! Concurrency contract (`OWNERSHIP.tsv` line 11 & `docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1):
//! - Stores registered listeners in a copy-on-write `Arc<[Arc<dyn MomentumEventListener>]>`
//!   guarded by a strict `L6` leaf [`Mutex`].
//! - Broadcasts clone the `Arc` slice in O(1), **DROP the `L6` lock**, and then invoke every
//!   listener callback in registration order (Unlock-Before-Callback Law).

use std::sync::Arc;

use zenon_common::sync::{lock_rank, Mutex};
use zenon_nom::DetailedMomentum;

use crate::interface::MomentumEventListener;

/// Copy-on-write momentum event broadcaster (`chain.momentumEventManager`).
pub struct MomentumEventHub {
    listeners: Mutex<Arc<[Arc<dyn MomentumEventListener>]>>,
}

impl Default for MomentumEventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl MomentumEventHub {
    /// Creates an empty [`MomentumEventHub`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            listeners: Mutex::with_rank(Arc::from([]), lock_rank::L6),
        }
    }

    /// Registers `listener` at the tail of the broadcast list (preserving registration order).
    pub fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        let mut guard = self.listeners.lock();
        let mut next = Vec::with_capacity(guard.len() + 1);
        next.extend(guard.iter().cloned());
        next.push(listener);
        *guard = Arc::from(next);
    }

    /// Unregisters the first matching `listener` pointer from the broadcast list (no-op if absent).
    pub fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        let target = arc_data_ptr(listener);
        let mut guard = self.listeners.lock();
        if let Some(pos) = guard.iter().position(|cur| arc_data_ptr(cur) == target) {
            let mut next = Vec::with_capacity(guard.len() - 1);
            next.extend(guard[..pos].iter().cloned());
            next.extend(guard[pos + 1..].iter().cloned());
            *guard = Arc::from(next);
        }
    }

    /// Returns `true` if `listener` (by pointer identity) is currently registered.
    #[must_use]
    pub fn contains(&self, listener: &Arc<dyn MomentumEventListener>) -> bool {
        let target = arc_data_ptr(listener);
        self.listeners
            .lock()
            .iter()
            .any(|cur| arc_data_ptr(cur) == target)
    }

    /// Returns the number of currently registered listeners.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.listeners.lock().len()
    }

    /// Returns `true` if no listeners are registered.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.listeners.lock().is_empty()
    }

    /// Broadcasts `insert_momentum` to all registered listeners in registration order after
    /// releasing the `L6` lock.
    pub fn broadcast_insert_momentum(&self, detailed: &DetailedMomentum) {
        let snapshot = Arc::clone(&*self.listeners.lock());
        for listener in snapshot.iter() {
            listener.insert_momentum(detailed);
        }
    }

    /// Broadcasts `delete_momentum` to all registered listeners in registration order after
    /// releasing the `L6` lock.
    pub fn broadcast_delete_momentum(&self, detailed: &DetailedMomentum) {
        let snapshot = Arc::clone(&*self.listeners.lock());
        for listener in snapshot.iter() {
            listener.delete_momentum(detailed);
        }
    }
}

#[inline]
fn arc_data_ptr(arc: &Arc<dyn MomentumEventListener>) -> *const () {
    Arc::as_ptr(arc) as *const ()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zenon_nom::Momentum;

    use super::*;

    struct ReentrantListener {
        id: usize,
        hub: Arc<MomentumEventHub>,
        order: Arc<Mutex<Vec<(usize, bool)>>>,
        self_unregister_on_delete: bool,
        calls: AtomicUsize,
    }

    impl MomentumEventListener for ReentrantListener {
        fn insert_momentum(&self, _: &DetailedMomentum) {
            // Re-entering `hub.len()` acquires L6 — would panic on L6->L6 rank inversion or
            // deadlock if `broadcast_insert_momentum` had not dropped its L6 lock first!
            let _ = self.hub.len();
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.order.lock().push((self.id, true));
        }

        fn delete_momentum(&self, _: &DetailedMomentum) {
            let _ = self.hub.len();
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.order.lock().push((self.id, false));
            if self.self_unregister_on_delete {
                // Verify reentrant mutation during callback is deadlock-free.
                let noop: Arc<dyn MomentumEventListener> = Arc::new(NoopListener);
                self.hub.register(Arc::clone(&noop));
                self.hub.unregister(&noop);
            }
        }
    }

    struct NoopListener;
    impl MomentumEventListener for NoopListener {
        fn insert_momentum(&self, _: &DetailedMomentum) {}
        fn delete_momentum(&self, _: &DetailedMomentum) {}
    }

    #[test]
    fn broadcast_preserves_order_and_unlocks_before_callbacks() {
        let hub = Arc::new(MomentumEventHub::new());
        let order = Arc::new(Mutex::new(Vec::new()));

        let l1 = Arc::new(ReentrantListener {
            id: 1,
            hub: Arc::clone(&hub),
            order: Arc::clone(&order),
            self_unregister_on_delete: true,
            calls: AtomicUsize::new(0),
        });
        let l2 = Arc::new(ReentrantListener {
            id: 2,
            hub: Arc::clone(&hub),
            order: Arc::clone(&order),
            self_unregister_on_delete: false,
            calls: AtomicUsize::new(0),
        });

        let dyn1: Arc<dyn MomentumEventListener> = l1;
        let dyn2: Arc<dyn MomentumEventListener> = l2;
        hub.register(Arc::clone(&dyn1));
        hub.register(Arc::clone(&dyn2));
        assert_eq!(hub.len(), 2);

        let detailed = DetailedMomentum::new(Momentum::default(), Vec::new());
        hub.broadcast_insert_momentum(&detailed);
        hub.broadcast_delete_momentum(&detailed);

        assert_eq!(
            *order.lock(),
            vec![(1, true), (2, true), (1, false), (2, false)]
        );

        hub.unregister(&dyn1);
        assert_eq!(hub.len(), 1);
        order.lock().clear();
        hub.broadcast_insert_momentum(&detailed);
        assert_eq!(*order.lock(), vec![(2, true)]);
    }
}
