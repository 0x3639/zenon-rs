//! Port of Go `pillar/manager_gate_test.go` plus manager lifecycle/coinbase/gate tests.

use std::sync::Arc;
use std::time::Duration;

use zenon_common::params::ProtocolParams;
use zenon_common::time::{unix_secs_to_system_time, MockClock};
use zenon_common::types::Address;
use zenon_consensus::{EventListener, ProducerEvent};
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::interfaces::Manager;
use crate::manager::{new_pillar_with_params, should_process};
use crate::tests::stubs::{GateBroadcaster, StubChain, StubConsensus};

#[test]
fn test_should_process_follows_ready_to_produce() {
    let clock = MockClock::from_unix(100);
    let event = ProducerEvent {
        start_time: unix_secs_to_system_time(100),
        end_time: unix_secs_to_system_time(110),
        producer: Address::ZERO,
        name: String::new(),
    };

    let err = should_process(&GateBroadcaster { ready: false }, None, &clock, &event)
        .expect_err("expected ErrSyncNotDone while not ready");
    assert!(
        matches!(err, PillarError::SyncNotDone),
        "expected SyncNotDone, got {err:?}"
    );

    let err = should_process(&GateBroadcaster { ready: true }, None, &clock, &event)
        .expect_err("expected the gate to pass to the coinbase check");
    assert!(
        matches!(err, PillarError::PillarNotDefined),
        "expected PillarNotDefined, got {err:?}"
    );
}

#[test]
fn test_should_process_all_gates() {
    let clock = MockClock::from_unix(100);
    let kp = KeyPair::from_seed([0x11; 32]);
    let other_kp = KeyPair::from_seed([0x22; 32]);
    let ready = GateBroadcaster { ready: true };

    let wrong_producer = ProducerEvent {
        start_time: unix_secs_to_system_time(95),
        end_time: unix_secs_to_system_time(105),
        producer: other_kp.address,
        name: "other".into(),
    };
    assert!(matches!(
        should_process(&ready, Some(&kp), &clock, &wrong_producer),
        Err(PillarError::NotOurEvent)
    ));

    let future_event = ProducerEvent {
        start_time: unix_secs_to_system_time(101),
        end_time: unix_secs_to_system_time(111),
        producer: kp.address,
        name: "ours".into(),
    };
    assert!(matches!(
        should_process(&ready, Some(&kp), &clock, &future_event),
        Err(PillarError::EventHasNotStarted)
    ));

    let past_event = ProducerEvent {
        start_time: unix_secs_to_system_time(80),
        end_time: unix_secs_to_system_time(99),
        producer: kp.address,
        name: "ours".into(),
    };
    assert!(matches!(
        should_process(&ready, Some(&kp), &clock, &past_event),
        Err(PillarError::EventEnded)
    ));

    let active_event = ProducerEvent {
        start_time: unix_secs_to_system_time(95),
        end_time: unix_secs_to_system_time(105),
        producer: kp.address,
        name: "ours".into(),
    };
    should_process(&ready, Some(&kp), &clock, &active_event).expect("active event should pass");
}

#[tokio::test]
async fn test_manager_lifecycle_and_coinbase() {
    let chain = Arc::new(StubChain::new());
    let consensus = Arc::new(StubConsensus::new());
    let broadcaster = Arc::new(GateBroadcaster { ready: false });
    let params = Arc::new(ProtocolParams::default());

    let mgr = new_pillar_with_params(
        chain,
        Arc::clone(&consensus) as Arc<dyn zenon_consensus::Consensus>,
        broadcaster,
        params,
    );
    assert_eq!(mgr.get_coin_base(), None);

    // Stopping before Start must succeed cleanly (node cleanup-on-error path)
    // AND mark the worker stopped so later `process` calls return `None`.
    mgr.stop().await.expect("stop before start");
    let kp = Arc::new(KeyPair::from_seed([0x33; 32]));
    let ev = ProducerEvent {
        start_time: unix_secs_to_system_time(100),
        end_time: unix_secs_to_system_time(100) + Duration::from_secs(10),
        producer: kp.address,
        name: "ours".into(),
    };
    assert!(
        mgr.process(ev.clone()).await.is_none(),
        "process after stop-before-start must return None"
    );

    mgr.init().expect("init");
    mgr.start().expect("start");
    // Double start is idempotent and does not register duplicate listeners.
    mgr.start().expect("second start");
    assert_eq!(consensus.registered.lock().len(), 1);

    mgr.set_coin_base(Some(Arc::clone(&kp)));
    assert_eq!(mgr.get_coin_base(), Some(kp.address));

    // Switching coinbase updates both manager and worker.
    let kp2 = Arc::new(KeyPair::from_seed([0x44; 32]));
    mgr.set_coin_base(Some(Arc::clone(&kp2)));
    assert_eq!(mgr.get_coin_base(), Some(kp2.address));

    mgr.set_coin_base(None);
    assert_eq!(mgr.get_coin_base(), None);

    mgr.stop().await.expect("stop after start");
    assert_eq!(consensus.registered.lock().len(), 0);

    // Late event arriving after stop is dropped without spawning a task.
    mgr.new_producer_event(ev.clone());

    // Calling process after stop returns None immediately.
    assert!(mgr.process(ev).await.is_none());

    // Stop is idempotent.
    mgr.stop().await.expect("second stop");
}
