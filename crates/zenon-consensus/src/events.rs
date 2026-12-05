//! Producer-slot event types and listener registry (`consensus/events.go` & `consensus/interfaces.go`).
//!
//! Concurrency contract (`OWNERSHIP.tsv` & `docs/ARCHITECTURE_UPGRADE_PLAN.md` §7.1):
//! - Stores registered listeners in a copy-on-write `Arc<[Arc<dyn EventListener>]>` slice guarded
//!   by a strict `L6` leaf [`Mutex`].
//! - Broadcasts clone the `Arc` pointer in `O(1)`, **DROP the `L6` lock**, and only then invoke
//!   listener callbacks in registration order (Unlock-Before-Callback Law).

use std::sync::Arc;
use std::time::SystemTime;

use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Address;

/// One momentum-production slot of an election tick (`consensus.ProducerEvent`):
/// the pillar named `name`, producing from address `producer`, is expected to produce
/// exactly one momentum in the `BlockTime`-second window `[start_time, end_time)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProducerEvent {
    pub start_time: SystemTime,
    pub end_time: SystemTime,
    pub producer: Address,
    pub name: String,
}

/// Receives every [`ProducerEvent`] at its start time (`consensus.EventListener`).
pub trait EventListener: Send + Sync {
    fn new_producer_event(&self, event: ProducerEvent);
}

/// Alias for [`EventListener`] matching v2 naming conventions.
pub use EventListener as ConsensusEventListener;

/// Registers and unregisters producer-event listeners (`consensus.EventManager`).
pub trait EventManager: Send + Sync {
    fn register(&self, callback: Arc<dyn EventListener>);
    fn unregister(&self, callback: &Arc<dyn EventListener>);
}

/// Copy-on-write thread-safe producer event dispatcher (`consensus.eventManager`).
pub struct ConsensusEventManager {
    listeners: Mutex<Arc<[Arc<dyn EventListener>]>>,
}

impl Default for ConsensusEventManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsensusEventManager {
    /// Creates an empty event manager (`consensus.newEventManager`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            listeners: Mutex::with_rank(Arc::from([]), lock_rank::L6),
        }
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

    /// Broadcasts `event` to all registered listeners in registration order.
    ///
    /// Clones the copy-on-write `Arc` slice in `O(1)` and drops the `L6` lock BEFORE invoking any
    /// listener callback so re-entrant register/unregister cannot deadlock or invert lock ranks.
    pub fn broadcast_new_producer_event(&self, event: ProducerEvent) {
        let snapshot = Arc::clone(&*self.listeners.lock());
        for listener in snapshot.iter() {
            listener.new_producer_event(event.clone());
        }
    }
}

impl EventManager for ConsensusEventManager {
    fn register(&self, callback: Arc<dyn EventListener>) {
        let mut guard = self.listeners.lock();
        let mut next = Vec::with_capacity(guard.len() + 1);
        next.extend(guard.iter().cloned());
        next.push(callback);
        *guard = Arc::from(next);
    }

    fn unregister(&self, callback: &Arc<dyn EventListener>) {
        let target = arc_data_ptr(callback);
        let mut guard = self.listeners.lock();
        if let Some(pos) = guard.iter().position(|cur| arc_data_ptr(cur) == target) {
            let mut next = Vec::with_capacity(guard.len() - 1);
            next.extend(guard[..pos].iter().cloned());
            next.extend(guard[pos + 1..].iter().cloned());
            *guard = Arc::from(next);
        }
    }
}

#[inline]
fn arc_data_ptr(arc: &Arc<dyn EventListener>) -> *const () {
    Arc::as_ptr(arc) as *const ()
}

#[cfg(test)]
mod tests {
    use zenon_common::sync::Mutex;
    use zenon_common::time::unix_secs_to_system_time;

    use super::*;

    struct RecordingListener {
        events: Mutex<Vec<ProducerEvent>>,
    }

    impl RecordingListener {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                events: Mutex::new(Vec::new()),
            })
        }
    }

    impl EventListener for RecordingListener {
        fn new_producer_event(&self, event: ProducerEvent) {
            self.events.lock().push(event);
        }
    }

    #[test]
    fn register_broadcast_and_unregister() {
        let mgr = ConsensusEventManager::new();
        assert!(mgr.is_empty());

        let l1 = RecordingListener::new();
        let l2 = RecordingListener::new();
        let l1_dyn: Arc<dyn EventListener> = l1.clone();
        let l2_dyn: Arc<dyn EventListener> = l2.clone();

        mgr.register(l1_dyn.clone());
        mgr.register(l2_dyn.clone());
        assert_eq!(mgr.len(), 2);

        let ev = ProducerEvent {
            start_time: unix_secs_to_system_time(100),
            end_time: unix_secs_to_system_time(110),
            producer: Address::ZERO,
            name: "p1".to_string(),
        };
        mgr.broadcast_new_producer_event(ev.clone());
        assert_eq!(l1.events.lock().len(), 1);
        assert_eq!(l2.events.lock().len(), 1);

        mgr.unregister(&l1_dyn);
        assert_eq!(mgr.len(), 1);
        mgr.broadcast_new_producer_event(ev);
        assert_eq!(l1.events.lock().len(), 1);
        assert_eq!(l2.events.lock().len(), 2);
    }

    #[test]
    fn reentrant_unregister_during_broadcast_does_not_deadlock() {
        struct SelfUnregister {
            mgr: Arc<ConsensusEventManager>,
            self_ref: Mutex<Option<Arc<dyn EventListener>>>,
            calls: Mutex<usize>,
        }

        impl EventListener for SelfUnregister {
            fn new_producer_event(&self, _event: ProducerEvent) {
                // Re-entering `mgr.len()` and `mgr.unregister()` acquires `L6` — would deadlock
                // or panic on `L6 -> L6` rank inversion if `broadcast_new_producer_event` had not
                // dropped its `L6` guard before invoking callbacks!
                let _ = self.mgr.len();
                *self.calls.lock() += 1;
                if let Some(me) = self.self_ref.lock().take() {
                    self.mgr.unregister(&me);
                }
            }
        }

        let mgr = Arc::new(ConsensusEventManager::new());
        let listener = Arc::new(SelfUnregister {
            mgr: mgr.clone(),
            self_ref: Mutex::new(None),
            calls: Mutex::new(0),
        });
        let listener_dyn: Arc<dyn EventListener> = listener.clone();
        *listener.self_ref.lock() = Some(listener_dyn.clone());
        mgr.register(listener_dyn);

        let ev = ProducerEvent {
            start_time: unix_secs_to_system_time(200),
            end_time: unix_secs_to_system_time(210),
            producer: Address::ZERO,
            name: "self-unreg".to_string(),
        };
        mgr.broadcast_new_producer_event(ev.clone());
        mgr.broadcast_new_producer_event(ev);
        assert_eq!(*listener.calls.lock(), 1);
        assert!(mgr.is_empty());
    }
}
