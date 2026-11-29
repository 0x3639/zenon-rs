//! Producer-slot event types and listener registry (`consensus/events.go` & `consensus/interfaces.go`).
//!
//! Follows `OWNERSHIP.tsv`: clones listener `Arc` slice under `parking_lot::RwLock::read()` and
//! invokes callbacks AFTER releasing the lock so re-entrant register/unregister cannot deadlock.

use std::sync::Arc;
use std::time::SystemTime;

use parking_lot::RwLock;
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

/// Registers and unregisters producer-event listeners (`consensus.EventManager`).
pub trait EventManager: Send + Sync {
    fn register(&self, callback: Arc<dyn EventListener>);
    fn unregister(&self, callback: &Arc<dyn EventListener>);
}

/// Thread-safe producer event dispatcher (`consensus.eventManager`).
#[derive(Default)]
pub struct ConsensusEventManager {
    listeners: RwLock<Vec<Arc<dyn EventListener>>>,
}

impl ConsensusEventManager {
    /// Creates an empty event manager (`consensus.newEventManager`).
    pub fn new() -> Self {
        Self {
            listeners: RwLock::new(Vec::new()),
        }
    }

    /// Broadcasts `event` to all registered listeners in registration order.
    ///
    /// Clones the listener slice under read lock and drops the lock before invoking callbacks.
    pub fn broadcast_new_producer_event(&self, event: ProducerEvent) {
        let listeners: Vec<Arc<dyn EventListener>> = self.listeners.read().clone();
        for listener in listeners {
            listener.new_producer_event(event.clone());
        }
    }
}

impl EventManager for ConsensusEventManager {
    fn register(&self, callback: Arc<dyn EventListener>) {
        self.listeners.write().push(callback);
    }

    fn unregister(&self, callback: &Arc<dyn EventListener>) {
        let mut listeners = self.listeners.write();
        if let Some(pos) = listeners
            .iter()
            .position(|current| Arc::ptr_eq(current, callback))
        {
            listeners.remove(pos);
        }
    }
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;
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
        let l1 = RecordingListener::new();
        let l2 = RecordingListener::new();
        let l1_dyn: Arc<dyn EventListener> = l1.clone();
        let l2_dyn: Arc<dyn EventListener> = l2.clone();

        mgr.register(l1_dyn.clone());
        mgr.register(l2_dyn.clone());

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
    }
}
