//! Momentum event hub (`chain/momentum_events.go`).
//!
//! Follows `OWNERSHIP.tsv` line 11:
//! - Guards the listener list with `parking_lot::RwLock<Vec<Arc<dyn MomentumEventListener>>>`.
//! - Clones the listener slice under read lock and invokes callbacks AFTER releasing the lock,
//!   in registration order.

use std::sync::Arc;

use parking_lot::RwLock;
use zenon_nom::DetailedMomentum;

use crate::interface::{MomentumEventListener, MomentumEventManager};

/// Concrete [`MomentumEventManager`] (`chain.momentumEventManager`).
pub struct MomentumEventHub {
    listeners: RwLock<Vec<Arc<dyn MomentumEventListener>>>,
}

impl Default for MomentumEventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl MomentumEventHub {
    /// Creates an empty [`MomentumEventHub`].
    pub fn new() -> Self {
        Self {
            listeners: RwLock::new(Vec::new()),
        }
    }

    /// Broadcasts `insert_momentum` to all registered listeners in registration order,
    /// releasing the internal lock before invoking callbacks.
    pub fn broadcast_insert_momentum(&self, detailed: &DetailedMomentum) {
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener.insert_momentum(detailed);
        }
    }

    /// Broadcasts `delete_momentum` to all registered listeners in registration order,
    /// releasing the internal lock before invoking callbacks.
    pub fn broadcast_delete_momentum(&self, detailed: &DetailedMomentum) {
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener.delete_momentum(detailed);
        }
    }
}

#[inline]
fn arc_data_ptr(arc: &Arc<dyn MomentumEventListener>) -> *const () {
    Arc::as_ptr(arc) as *const ()
}

impl MomentumEventManager for MomentumEventHub {
    fn register(&self, listener: Arc<dyn MomentumEventListener>) {
        self.listeners.write().push(listener);
    }

    fn unregister(&self, listener: &Arc<dyn MomentumEventListener>) {
        let target = arc_data_ptr(listener);
        let mut listeners = self.listeners.write();
        if let Some(pos) = listeners.iter().position(|cur| arc_data_ptr(cur) == target) {
            listeners.remove(pos);
        }
    }
}
