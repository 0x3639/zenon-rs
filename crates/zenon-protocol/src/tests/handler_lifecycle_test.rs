//! Port of `handler_admission_test.go`, `handler_announce_test.go`,
//! `handler_stop_test.go`, `fetcher_relay_test.go`, the two ProtocolManager
//! tests in `sidechain_rejection_test.go`, plus `broadcaster.rs` unit tests.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;
use tokio::time::{timeout, Duration};
use zenon_chain::Genesis;
use zenon_common::cancel::CancellationToken;
use zenon_common::logs::SaveLogs;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Hash, HashHeight};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
    BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_p2p::{BoxFuture, DiscReason, Msg, MsgReadWriter, MsgReader, MsgWriter, P2pError};
use zenon_store::{Patch, StoreConfig, VersionedStore};
use zenon_vm::verifier::VerifierError;
use zenon_vm::VmExecError;

use crate::broadcaster::new_broadcaster_with_fatal;
use crate::clock::{tokio_now, SteppedClock};
use crate::error::{Error, ProtocolError};
use crate::fetcher::{Fetcher, FetcherConfig};
use crate::handler::ProtocolManager;
use crate::interfaces::{
    Broadcaster, ChainBridge, ChainManager, GossipAdmission, InsertChainResult, TxPool,
};
use crate::peer::Peer;
use crate::protocol::{StatusData, STATUS_MSG};
use crate::sidechain_rejection::account_block_failure;
use crate::sync::IDLE_DRAIN_CYCLE;
use crate::tests::{hash_of, new_stub_peer, ReadinessBridge, StubChainBridge, StubP2pPeer};

// --- handler_stop_test.go ----------------------------------------------------

/// `TestProtocolManagerStopTwice`.
#[tokio::test]
async fn protocol_manager_stop_twice() {
    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    pm.stop().await;
    pm.stop().await;
}

/// `TestProtocolManagerStartStop`.
#[tokio::test]
async fn protocol_manager_start_stop() {
    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    pm.start();
    timeout(Duration::from_secs(5), pm.stop())
        .await
        .expect("stop() did not return within 5s");
    // Calling start() after stop() must be a no-op and leave no running loops.
    pm.start();
    assert_eq!(Arc::strong_count(&pm), 1, "a loop is running");
}

// --- handler_announce_test.go ------------------------------------------------

/// A connection that arrives while the manager stops is refused before its handshake
/// (`TestAnnouncePeerReturnsAfterStop`).
#[tokio::test]
async fn handle_refuses_after_stop() {
    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    pm.stop().await;
    let peer = new_stub_peer(1);
    let err = timeout(Duration::from_secs(5), pm.handle(Arc::clone(&peer)))
        .await
        .expect("handle blocked after stop")
        .expect_err("handle admitted a peer after stop");
    assert!(matches!(err, ProtocolError::ShuttingDown));
    assert!(pm.peers.peer(&peer.id).is_none());
}

// --- sidechain_rejection_test.go (ProtocolManager tests) ---------------------

/// `TestRejectPeerQuarantinesOnlyOnSideChainRejection`.
#[tokio::test]
async fn reject_peer_quarantines_only_on_side_chain_rejection() {
    let clock = SteppedClock::new();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), clock.now_fn());
    let p = new_stub_peer(1);
    pm.peers.register(Arc::clone(&p)).unwrap();

    // Non-SideChainRejected error does not quarantine or remove.
    let ((), logs) = SaveLogs::of(|| pm.reject_peer(&p.id, &Error::msg("other failure")));
    assert_eq!(logs, "");
    assert!(!pm.quarantined(&p.id));
    assert!(pm.peers.peer(&p.id).is_some());

    // SideChainRejected quarantines and removes.
    let rejected = Error::wrap(
        ProtocolError::side_chain_rejected(
            HashHeight {
                height: 5,
                hash: hash_of(5),
            },
            Error::from(VerifierError::MSignatureInvalid),
        ),
        "Block import failed",
    );
    let ((), logs) = SaveLogs::of(|| pm.reject_peer(&p.id, &rejected));
    // `rejectOrigin` writes one warning.
    assert_eq!(logs.matches(" level=warn ").count(), 1, "{logs}");
    assert!(pm.quarantined(&p.id));
    assert!(pm.peers.peer(&p.id).is_none());
    pm.stop().await;
}

/// Which import failures cost the deliverer its connection (go-zenon-v1 `isValidationRejection`).
#[tokio::test]
async fn reject_peer_spares_only_what_is_no_fault_of_the_peer() {
    let clock = SteppedClock::new();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), clock.now_fn());
    let momentum = HashHeight {
        height: 5,
        hash: hash_of(5),
    };
    let shape = || Error::msg("shape of the batch");
    let cases = [
        ("does not chain", Error::batch_rejected(shape()), true),
        ("misplaced", Error::batch_misplaced(shape()), false),
        ("inconclusive", Error::batch_inconclusive(shape()), false),
        (
            "ahead of the clock",
            Error::side_chain_rejected(momentum, VerifierError::MTimestampInTheFuture.into()),
            true,
        ),
        (
            "account-block that panics the VM",
            account_block_failure(
                momentum,
                BLOCK_TYPE_USER_SEND,
                VmExecError::vm_panic("boom").into(),
            ),
            true,
        ),
        (
            "contract receive this node can't execute",
            account_block_failure(
                momentum,
                BLOCK_TYPE_CONTRACT_RECEIVE,
                VmExecError::vm_panic("boom").into(),
            ),
            false,
        ),
        (
            "panic elsewhere",
            VmExecError::vm_panic("boom").into(),
            false,
        ),
        (
            "internal",
            VerifierError::Internal("storage failed".into()).into(),
            false,
        ),
        (
            "deferred",
            Error::import_deferred(clock.now_fn()(), Some(shape())),
            false,
        ),
    ];
    for (seed, (name, err, dropped)) in cases.into_iter().enumerate() {
        let p = new_stub_peer(seed as u8 + 1);
        pm.peers.register(Arc::clone(&p)).unwrap();
        pm.report_import_failure(&p.id, &Error::wrap(err, "Block import failed"));
        assert_eq!(pm.quarantined(&p.id), dropped, "{name}");
        assert_eq!(pm.peers.peer(&p.id).is_none(), dropped, "{name}");
    }
    pm.stop().await;
}

/// `TestHandleRefusesQuarantinedPeerBeforeHandshake`.
#[tokio::test]
async fn handle_refuses_quarantined_peer_before_handshake() {
    let clock = SteppedClock::new();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), clock.now_fn());
    let p = new_stub_peer(2);
    pm.quarantine.add(&p.id);

    let err = pm
        .handle(Arc::clone(&p))
        .await
        .expect_err("expected refusal");
    assert!(matches!(err, ProtocolError::PeerQuarantined));
    assert!(pm.peers.peer(&p.id).is_none());

    // After the quarantine period elapses, handle proceeds past the quarantine
    // gate (failing only at the stub rw handshake, not with PeerQuarantined).
    clock.advance(crate::quarantine::PEER_QUARANTINE_PERIOD);
    let err2 = pm
        .handle(Arc::clone(&p))
        .await
        .expect_err("stub rw fails handshake");
    assert!(
        !matches!(err2, ProtocolError::PeerQuarantined),
        "peer remained quarantined after PEER_QUARANTINE_PERIOD: {err2}"
    );
    pm.stop().await;
}

// --- handler_admission_test.go -----------------------------------------------

struct GatedStatusRw {
    reading: Notify,
    release: Notify,
    hold: Notify,
    reading_set: AtomicBool,
    released: AtomicBool,
    held_done: AtomicBool,
    served: AtomicBool,
    status: Vec<u8>,
}

impl GatedStatusRw {
    fn new() -> Arc<Self> {
        let s = StatusData {
            protocol_version: 1,
            network_id: 1,
            td: 0,
            current_block: Hash::ZERO,
            genesis_block: Hash::ZERO,
        };
        let buf = s.rlp_encode_to_vec();
        Arc::new(Self {
            reading: Notify::new(),
            release: Notify::new(),
            hold: Notify::new(),
            reading_set: AtomicBool::new(false),
            released: AtomicBool::new(false),
            held_done: AtomicBool::new(false),
            served: AtomicBool::new(false),
            status: buf,
        })
    }

    async fn wait_reading(&self) {
        if !self.reading_set.load(Ordering::SeqCst) {
            self.reading.notified().await;
        }
    }

    fn release_handshake(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.release.notify_waiters();
    }

    fn release_hold(&self) {
        self.held_done.store(true, Ordering::SeqCst);
        self.hold.notify_waiters();
    }
}

impl MsgReader for GatedStatusRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async move {
            if self.served.load(Ordering::SeqCst) {
                while !self.held_done.load(Ordering::SeqCst) {
                    self.hold.notified().await;
                }
                return Err(P2pError::other("stream closed"));
            }
            self.reading_set.store(true, Ordering::SeqCst);
            self.reading.notify_waiters();
            while !self.released.load(Ordering::SeqCst) {
                self.release.notified().await;
            }
            self.served.store(true, Ordering::SeqCst);
            Ok(Msg::with_declared_size(
                STATUS_MSG,
                self.status.len() as u32,
                self.status.clone(),
            ))
        })
    }
}

impl MsgWriter for GatedStatusRw {
    fn write_msg(&self, _msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        Box::pin(async { Ok(()) })
    }
}

impl MsgReadWriter for GatedStatusRw {}

fn downloader_has(pm: &ProtocolManager, id: &str) -> bool {
    pm.downloader.has_peer(id)
}

async fn await_admitted(pm: &ProtocolManager, id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while pm.peers.peer(id).is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "connection was not admitted after handshake"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let _g = pm.admission.lock();
}

/// `TestAdmissionRefusesPeerQuarantinedDuringHandshake`.
#[tokio::test]
async fn admission_refuses_peer_quarantined_during_handshake() {
    let clock = SteppedClock::new();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), clock.now_fn());
    let rw = GatedStatusRw::new();
    let p = Arc::new(Peer::new(
        1,
        1,
        StubP2pPeer::new(3),
        Arc::clone(&rw) as Arc<dyn MsgReadWriter>,
    ));

    let pm_h = Arc::clone(&pm);
    let p_h = Arc::clone(&p);
    let handle_task = tokio::spawn(async move { pm_h.handle(p_h).await });

    timeout(Duration::from_secs(10), rw.wait_reading())
        .await
        .expect("handshake did not start");

    let rejected = Error::wrap(
        ProtocolError::side_chain_rejected(
            HashHeight {
                height: 9,
                hash: hash_of(9),
            },
            Error::from(VerifierError::MChangesHashInvalid),
        ),
        "Block import failed",
    );
    pm.reject_peer(&p.id, &rejected);
    assert!(pm.quarantined(&p.id));
    assert!(pm.peers.peer(&p.id).is_none());

    rw.release_handshake();
    let res = timeout(Duration::from_secs(10), handle_task)
        .await
        .expect("handle did not exit")
        .unwrap();
    let err = res.expect_err("expected refusal");
    assert!(matches!(err, ProtocolError::PeerQuarantined));
    assert!(pm.peers.peer(&p.id).is_none());
    assert!(!downloader_has(&pm, &p.id));
    pm.stop().await;
}

/// `TestAdmissionAdmitsPeerAfterHandshake`.
#[tokio::test]
async fn admission_admits_peer_after_handshake() {
    let clock = SteppedClock::new();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), clock.now_fn());
    let rw = GatedStatusRw::new();
    let p = Arc::new(Peer::new(
        1,
        1,
        StubP2pPeer::new(4),
        Arc::clone(&rw) as Arc<dyn MsgReadWriter>,
    ));

    let pm_h = Arc::clone(&pm);
    let p_h = Arc::clone(&p);
    let handle_task = tokio::spawn(async move { pm_h.handle(p_h).await });

    timeout(Duration::from_secs(10), rw.wait_reading())
        .await
        .expect("handshake did not start");
    rw.release_handshake();

    await_admitted(&pm, &p.id).await;
    assert!(pm.peers.peer(&p.id).is_some());
    assert!(downloader_has(&pm, &p.id));

    rw.release_hold();
    let _ = timeout(Duration::from_secs(10), handle_task)
        .await
        .expect("handle did not finish");
    assert!(pm.peers.peer(&p.id).is_none());
    pm.stop().await;
}

/// `TestRejectPeerRemovesAdmittedConnection`.
#[tokio::test]
async fn reject_peer_removes_admitted_connection() {
    let clock = SteppedClock::new();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), clock.now_fn());
    let rw = GatedStatusRw::new();
    let rw_disc = Arc::clone(&rw);
    let (np, mut discs) =
        StubP2pPeer::with_disconnect(5, Some(Box::new(move || rw_disc.release_hold())));
    let p = Arc::new(Peer::new(
        1,
        1,
        np,
        Arc::clone(&rw) as Arc<dyn MsgReadWriter>,
    ));

    let pm_h = Arc::clone(&pm);
    let p_h = Arc::clone(&p);
    let handle_task = tokio::spawn(async move { pm_h.handle(p_h).await });

    timeout(Duration::from_secs(10), rw.wait_reading())
        .await
        .expect("handshake did not start");
    rw.release_handshake();
    await_admitted(&pm, &p.id).await;

    let rejected = Error::wrap(
        ProtocolError::side_chain_rejected(
            HashHeight {
                height: 12,
                hash: hash_of(12),
            },
            Error::from(VerifierError::MSignatureInvalid),
        ),
        "Block import failed",
    );
    pm.reject_peer(&p.id, &rejected);

    assert!(pm.quarantined(&p.id));
    assert!(pm.peers.peer(&p.id).is_none());
    assert!(!downloader_has(&pm, &p.id));
    let _ = timeout(Duration::from_secs(5), discs.recv())
        .await
        .expect("disconnect not called");
    let _ = timeout(Duration::from_secs(10), handle_task)
        .await
        .expect("handle did not exit");
    pm.stop().await;
}

// --- fetcher_relay_test.go ---------------------------------------------------

struct RelayStub {
    parent: Momentum,
    inserted: Notify,
    inserted_flag: AtomicBool,
}

impl TxPool for RelayStub {
    fn add_account_blocks(
        &self,
        _blocks: &[AccountBlock],
        _cancel: &CancellationToken,
    ) -> GossipAdmission {
        GossipAdmission::default()
    }
}

impl ChainManager for RelayStub {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn get_block(&self, hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
        Ok((hash == self.parent.hash)
            .then(|| Arc::new(DetailedMomentum::new(self.parent.clone(), Vec::new()))))
    }
    fn get_block_hashes_from_number(&self, _: u64, _: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn current_block(&self) -> Result<Momentum, Error> {
        Ok(self.parent.clone())
    }
    fn status(&self) -> Result<(u64, Hash, Hash), Error> {
        let head = self.current_block()?;
        Ok((head.height, head.hash, Hash::ZERO))
    }
    fn insert_chain(&self, momentums: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        self.inserted_flag.store(true, Ordering::SeqCst);
        self.inserted.notify_waiters();
        let rejected = Error::wrap(
            ProtocolError::side_chain_rejected(
                momentums[0].momentum.identifier(),
                Error::from(VerifierError::MSignatureInvalid),
            ),
            "Block import failed",
        );
        (0, Some(rejected))
    }
    fn insert_chain_moved(&self, chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        let (index, err) = self.insert_chain(chain);
        (index, false, err)
    }
}

/// A peer that delivers an invalid momentum is quarantined and disconnected
/// whether it answered the sync session or gossiped it (go-zenon-v1 `ImportBlock`).
#[tokio::test]
async fn fetcher_verdict_quarantines_the_deliverer() {
    let clock = SteppedClock::new();
    let mut parent = Momentum {
        height: 1,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();
    let mut block = Momentum {
        height: 2,
        previous_hash: parent.hash,
        timestamp_unix: parent.timestamp_unix + 10,
        ..Default::default()
    };
    block.hash = block.compute_hash();

    let stub = Arc::new(RelayStub {
        parent,
        inserted: Notify::new(),
        inserted_flag: AtomicBool::new(false),
    });
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&stub) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    let relayer = new_stub_peer(1);
    pm.peers.register(Arc::clone(&relayer)).unwrap();
    let bystander = new_stub_peer(2);
    pm.peers.register(Arc::clone(&bystander)).unwrap();

    pm.fetcher.start();
    pm.fetcher
        .enqueue(
            &relayer.id,
            Arc::new(DetailedMomentum::new(block, Vec::new())),
        )
        .unwrap();

    timeout(Duration::from_secs(10), async {
        while !stub.inserted_flag.load(Ordering::SeqCst) {
            stub.inserted.notified().await;
        }
    })
    .await
    .expect("fetcher did not import momentum within 10s");

    pm.fetcher.stop().await;
    assert!(pm.quarantined(&relayer.id));
    assert!(pm.peers.peer(&relayer.id).is_none());
    assert!(!pm.quarantined(&bystander.id));
    assert!(pm.peers.peer(&bystander.id).is_some());
    pm.stop().await;
}

// --- broadcaster.rs unit tests -----------------------------------------------

fn empty_momentum(momentum: &Momentum) -> (MomentumTransaction, DetailedMomentum) {
    (
        MomentumTransaction::new(momentum.clone(), Patch::new()),
        DetailedMomentum::new(momentum.clone(), Vec::new()),
    )
}

/// Verifies `BroadcasterImpl::create_momentum` (v2 atomic `add_momentum_transaction` +
/// coalesced `update_cache` verification + B3 `drain_storage` barrier) and
/// `BroadcasterImpl::create_account_block` on concrete `zenon_chain::Chain`.
#[tokio::test]
async fn broadcaster_cache_first_and_fail_closed_semantics() {
    let genesis_cfg = zenon_genesis::mock::embedded_genesis();
    let params = Arc::new(
        zenon_common::params::ProtocolParams::default()
            .with_spork_address(genesis_cfg.spork_address),
    );
    let dir = std::env::temp_dir().join(format!(
        "zenon-proto-bcast-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let genesis = zenon_genesis::new_genesis_with_params(genesis_cfg, Arc::clone(&params));
    let real_chain = zenon_chain::Chain::with_params(
        VersionedStore::open_mem(&dir, StoreConfig::default()).expect("open_mem"),
        "mem",
        false,
        Some(genesis),
        Arc::clone(&params),
    );
    real_chain.init().expect("chain init");
    real_chain.start().expect("chain start");

    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    let fatal = Arc::new(AtomicBool::new(false));
    let f_c = Arc::clone(&fatal);
    let b = new_broadcaster_with_fatal(
        Arc::clone(&real_chain),
        Arc::clone(&pm),
        Arc::new(move |_, _| f_c.store(true, Ordering::SeqCst)),
    );

    // 1. Valid local momentum commits atomically, passes update_cache alignment + B3 drain,
    //    and advances frontier height without calling fatal.
    let frontier1 = real_chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();
    let mut m2 = Momentum {
        version: 1,
        chain_identifier: real_chain.chain_identifier(),
        previous_hash: frontier1.hash,
        height: 2,
        timestamp_unix: frontier1.timestamp_unix + 10,
        ..Default::default()
    };
    m2.hash = m2.compute_hash();
    b.create_momentum(&|_| Some(empty_momentum(&m2)));
    assert!(!fatal.load(Ordering::SeqCst));
    assert_eq!(
        real_chain
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap()
            .height,
        2
    );

    // 2. Non-extending momentum fails add_momentum_transaction cleanly (fatal NOT called).
    let mut bad_m = Momentum {
        version: 1,
        chain_identifier: real_chain.chain_identifier(),
        previous_hash: hash_of(0x99),
        height: 5,
        timestamp_unix: frontier1.timestamp_unix + 50,
        ..Default::default()
    };
    bad_m.hash = bad_m.compute_hash();
    b.create_momentum(&|_| Some(empty_momentum(&bad_m)));
    assert!(!fatal.load(Ordering::SeqCst));
    assert_eq!(
        real_chain
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap()
            .height,
        2
    );

    // 3. CreateAccountBlock inserts into AccountPool and succeeds.
    assert!(!b.ready_to_produce());
    assert_eq!(b.sync_info().current_height, 0);
    let mut ab = AccountBlock {
        version: 1,
        chain_identifier: real_chain.chain_identifier(),
        address: zenon_common::types::Address([0x55; 20]),
        height: 1,
        ..Default::default()
    };
    ab.hash = ab.compute_hash();
    let transaction = AccountBlockTransaction::new(ab.clone(), Patch::new());
    b.create_account_block(transaction, &|transaction| {
        let insert = real_chain.acquire_insert("own block");
        real_chain.add_account_block_transaction(&insert, transaction)
    })
    .expect("create_account_block");
    assert_eq!(
        real_chain
            .get_uncommitted_account_blocks_by_address(ab.address)
            .len(),
        1
    );

    // 4. Stopped chain rejects subsequent create_momentum cleanly without panicking.
    let _ = real_chain.stop();
    let mut m3 = Momentum {
        version: 1,
        chain_identifier: real_chain.chain_identifier(),
        previous_hash: m2.hash,
        height: 3,
        timestamp_unix: m2.timestamp_unix + 10,
        ..Default::default()
    };
    m3.hash = m3.compute_hash();
    b.create_momentum(&|_| Some(empty_momentum(&m3)));
    pm.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

// --- M3 / L1 / L2 regression tests -------------------------------------------

struct FatalRecorder {
    handler: crate::FatalHandler,
    recorded: Arc<Mutex<Option<(String, String)>>>,
    notify: Arc<Notify>,
}

fn make_fatal_recorder() -> FatalRecorder {
    let recorded = Arc::new(Mutex::with_rank(None, lock_rank::L6));
    let notify = Arc::new(Notify::new());
    let rec_c = Arc::clone(&recorded);
    let n_c = Arc::clone(&notify);
    let handler: crate::FatalHandler = Arc::new(move |msg, err| {
        *rec_c.lock() = Some((msg.to_string(), err.to_string()));
        n_c.notify_waiters();
    });
    FatalRecorder {
        handler,
        recorded,
        notify,
    }
}

/// Regression test (M3): a panic inside `Fetcher`'s `insert_chain` callback
/// invokes `FatalHandler` rather than being silently swallowed.
#[tokio::test]
async fn fetcher_insert_chain_panic_invokes_fatal_handler() {
    let rec = make_fatal_recorder();

    let mut parent = Momentum {
        height: 1,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();

    let mut child = Momentum {
        height: 2,
        previous_hash: parent.hash,
        timestamp_unix: parent.timestamp_unix + 10,
        ..Default::default()
    };
    child.hash = child.compute_hash();

    let head = (parent.hash, parent.height);
    let fetcher = Fetcher::new(FetcherConfig {
        is_synced: Arc::new(|| true),
        current_head: Arc::new(move || head),
        has_momentum: Arc::new(|_| false),
        request_blocks: Arc::new(|_, _| Box::pin(async { Ok(()) })),
        import_block: Arc::new(|_| panic!("boom-fetcher-insert")),
        import_failed: Arc::new(|_, _| {}),
        on_imported: Arc::new(|_| {}),
        fatal: rec.handler,
        now: tokio_now(),
    });
    fetcher.start();
    fetcher
        .enqueue("peer-1", Arc::new(DetailedMomentum::new(child, Vec::new())))
        .expect("enqueue");

    timeout(Duration::from_secs(5), async {
        while rec.recorded.lock().is_none() {
            rec.notify.notified().await;
        }
    })
    .await
    .expect("fatal handler was not invoked on fetcher insert panic");

    let (msg, err) = rec.recorded.lock().clone().unwrap();
    assert!(msg.contains("fetcher"), "unexpected fatal msg: {msg}");
    assert!(
        err.contains("boom-fetcher-insert"),
        "unexpected fatal err: {err}"
    );
    fetcher.stop().await;
}

/// Regression test (M3): a panic inside `TxPool::add_account_blocks` on
/// `TX_MSG` invokes `FatalHandler`.
#[tokio::test]
async fn tx_msg_add_account_blocks_panic_invokes_fatal_handler() {
    struct PanicTxBridge;
    impl TxPool for PanicTxBridge {
        fn add_account_blocks(
            &self,
            _blocks: &[AccountBlock],
            _cancel: &CancellationToken,
        ) -> GossipAdmission {
            panic!("boom-txpool-add");
        }
    }
    impl ChainManager for PanicTxBridge {
        fn has_block(&self, _hash: Hash) -> bool {
            false
        }
        fn get_block_hashes_from_hash(
            &self,
            _hash: Hash,
            _amount: u64,
        ) -> Result<Vec<Hash>, Error> {
            Ok(Vec::new())
        }
        fn get_block(&self, _hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
            Ok(None)
        }
        fn get_block_hashes_from_number(&self, _: u64, _: u64) -> Result<Vec<Hash>, Error> {
            Ok(Vec::new())
        }
        fn current_block(&self) -> Result<Momentum, Error> {
            Ok(Momentum::default())
        }
        fn status(&self) -> Result<(u64, Hash, Hash), Error> {
            Ok((0, Hash::ZERO, Hash::ZERO))
        }
        fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
            (0, None)
        }
        fn insert_chain_moved(
            &self,
            _chain: &[Arc<DetailedMomentum>],
        ) -> (usize, bool, Option<Error>) {
            (0, false, None)
        }
    }

    let rec = make_fatal_recorder();
    let clock = SteppedClock::new();
    let pm = ProtocolManager::new_with_clock_and_fatal(
        1,
        1,
        Arc::new(PanicTxBridge),
        clock.now_fn(),
        rec.handler,
        None,
    );
    let (app, net) = zenon_p2p::msg_pipe();
    let p = Arc::new(Peer::new(1, 1, StubP2pPeer::new(9), net));

    let mut ab = AccountBlock {
        height: 1,
        ..Default::default()
    };
    ab.hash = ab.compute_hash();
    let payload = zenon_nom::encode_account_blocks(&[ab]).expect("encode");
    let app_s = Arc::clone(&app);
    let send_t = tokio::spawn(async move {
        let len = payload.len() as u32;
        app_s
            .write_msg(Msg::with_declared_size(
                crate::protocol::TX_MSG,
                len,
                payload,
            ))
            .await
            .expect("write TX_MSG");
    });

    pm.handle_msg(&p).await.expect("handle TX_MSG");
    send_t.await.unwrap();

    timeout(Duration::from_secs(5), async {
        while rec.recorded.lock().is_none() {
            rec.notify.notified().await;
        }
    })
    .await
    .expect("fatal handler was not invoked on TX_MSG panic");

    let (msg, err) = rec.recorded.lock().clone().unwrap();
    assert!(msg.contains("txpool"), "unexpected fatal msg: {msg}");
    assert!(
        err.contains("boom-txpool-add"),
        "unexpected fatal err: {err}"
    );
    app.close();
    pm.stop().await;
}

/// Bytes after the RLP list make `BLOCKS_MSG`, `NEW_BLOCK_MSG` and `TX_MSG` invalid: the
/// peer is told so and nothing in the message is used (go-zenon-v1 `wire.go`).
#[tokio::test]
async fn trailing_rlp_bytes_refused_on_blocks_new_block_and_tx_msgs() {
    struct TrailingBridge {
        parent: Momentum,
        inserted_dm: Notify,
        inserted_dm_count: AtomicUsize,
        added_txs: Mutex<Vec<Hash>>,
        tx_notify: Notify,
    }
    impl TxPool for TrailingBridge {
        fn add_account_blocks(
            &self,
            blocks: &[AccountBlock],
            _cancel: &CancellationToken,
        ) -> GossipAdmission {
            let mut g = self.added_txs.lock();
            for b in blocks {
                g.push(b.hash);
            }
            self.tx_notify.notify_one();
            GossipAdmission::default()
        }
    }
    impl ChainManager for TrailingBridge {
        fn has_block(&self, _hash: Hash) -> bool {
            false
        }
        fn get_block_hashes_from_hash(
            &self,
            _hash: Hash,
            _amount: u64,
        ) -> Result<Vec<Hash>, Error> {
            Ok(Vec::new())
        }
        fn get_block(&self, hash: Hash) -> Result<Option<Arc<DetailedMomentum>>, Error> {
            Ok((hash == self.parent.hash)
                .then(|| Arc::new(DetailedMomentum::new(self.parent.clone(), Vec::new()))))
        }
        fn get_block_hashes_from_number(&self, _: u64, _: u64) -> Result<Vec<Hash>, Error> {
            Ok(Vec::new())
        }
        fn current_block(&self) -> Result<Momentum, Error> {
            Ok(self.parent.clone())
        }
        fn status(&self) -> Result<(u64, Hash, Hash), Error> {
            let head = self.current_block()?;
            Ok((head.height, head.hash, Hash::ZERO))
        }
        fn insert_chain(&self, chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
            let (index, _, err) = self.insert_chain_moved(chain);
            (index, err)
        }
        fn insert_chain_moved(
            &self,
            _chain: &[Arc<DetailedMomentum>],
        ) -> (usize, bool, Option<Error>) {
            self.inserted_dm_count.fetch_add(1, Ordering::SeqCst);
            self.inserted_dm.notify_one();
            (0, false, None)
        }
    }

    let mut parent = Momentum {
        height: 10,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();
    let mut child = Momentum {
        height: 11,
        previous_hash: parent.hash,
        timestamp_unix: parent.timestamp_unix + 10,
        ..Default::default()
    };
    child.hash = child.compute_hash();

    let bridge = Arc::new(TrailingBridge {
        parent,
        inserted_dm: Notify::new(),
        inserted_dm_count: AtomicUsize::new(0),
        added_txs: Mutex::with_rank(Vec::new(), lock_rank::L6),
        tx_notify: Notify::new(),
    });
    let pm = ProtocolManager::new(1, 1, Arc::clone(&bridge) as Arc<dyn ChainBridge>);
    pm.fetcher.start();

    let (app, net) = zenon_p2p::msg_pipe();
    let p = Arc::new(Peer::new(1, 1, StubP2pPeer::new(11), net));
    p.set_td(10);
    pm.peers.register(Arc::clone(&p)).unwrap();

    let send_raw = |code: u64, raw: Vec<u8>| {
        let app_s = Arc::clone(&app);
        let pm_c = Arc::clone(&pm);
        let p_c = Arc::clone(&p);
        async move {
            let send_t = tokio::spawn(async move {
                let len = raw.len() as u32;
                app_s
                    .write_msg(Msg::with_declared_size(code, len, raw))
                    .await
                    .expect("write msg");
            });
            let res = pm_c.handle_msg(&p_c).await;
            send_t.await.unwrap();
            res
        }
    };

    let mut blocks_payload =
        zenon_nom::encode_detailed_momentums(&[DetailedMomentum::new(child.clone(), Vec::new())])
            .unwrap();
    let mut nb_payload =
        zenon_nom::encode_detailed_momentum(&DetailedMomentum::new(child.clone(), Vec::new()))
            .unwrap();
    let mut ab = AccountBlock {
        height: 1,
        ..Default::default()
    };
    ab.hash = ab.compute_hash();
    let ab_hash = ab.hash;
    let mut tx_payload = zenon_nom::encode_account_blocks(&[ab]).unwrap();

    let refused = |res: Result<(), Error>, what: &str| {
        let err = res.expect_err(what);
        assert_eq!(err.disc_reason(), DiscReason::PROTOCOL_ERROR, "{what}");
    };
    for (code, payload) in [
        (crate::protocol::BLOCKS_MSG, &mut blocks_payload),
        (crate::protocol::NEW_BLOCK_MSG, &mut nb_payload),
        (crate::protocol::TX_MSG, &mut tx_payload),
    ] {
        refused(
            send_raw(code, vec![0xc0, 0x00]).await,
            &format!("message {code}: empty list + 0x00"),
        );
        payload.push(0x00);
        refused(
            send_raw(code, payload.clone()).await,
            &format!("message {code}: valid list + 0x00"),
        );
    }

    // Without the extra byte the same messages are taken; that is all that arrives.
    nb_payload.pop();
    tx_payload.pop();
    send_raw(crate::protocol::NEW_BLOCK_MSG, nb_payload)
        .await
        .expect("NEW_BLOCK_MSG");
    send_raw(crate::protocol::TX_MSG, tx_payload)
        .await
        .expect("TX_MSG");
    timeout(Duration::from_secs(5), async {
        while bridge.inserted_dm_count.load(Ordering::SeqCst) == 0 {
            bridge.inserted_dm.notified().await;
        }
        while bridge.added_txs.lock().is_empty() {
            bridge.tx_notify.notified().await;
        }
    })
    .await
    .expect("well-formed messages were not used");
    assert_eq!(*bridge.added_txs.lock(), vec![ab_hash]);
    assert_eq!(bridge.inserted_dm_count.load(Ordering::SeqCst), 1);

    app.close();
    pm.fetcher.stop().await;
    pm.stop().await;
}

/// Regression test (L2): aborting a `ProtocolManager::handle` task after peer
/// admission unregisters the peer from `peers` and `downloader` and stops
/// broadcast cleanly so an immediate reconnect succeeds without
/// `ERR_ALREADY_REGISTERED`.
#[tokio::test]
async fn aborted_handle_task_unregisters_peer_and_allows_immediate_reconnect() {
    let clock = SteppedClock::new();
    let pm = ProtocolManager::new_with_clock(1, 1, Arc::new(StubChainBridge), clock.now_fn());

    let rw1 = GatedStatusRw::new();
    let p1 = Arc::new(Peer::new(
        1,
        1,
        StubP2pPeer::new(20),
        Arc::clone(&rw1) as Arc<dyn MsgReadWriter>,
    ));

    let pm_h1 = Arc::clone(&pm);
    let p1_h = Arc::clone(&p1);
    let handle_task1 = tokio::spawn(async move { pm_h1.handle(p1_h).await });

    timeout(Duration::from_secs(5), rw1.wait_reading())
        .await
        .expect("first handshake did not start");
    rw1.release_handshake();
    await_admitted(&pm, &p1.id).await;
    assert!(pm.peers.peer(&p1.id).is_some());

    // Abort the handler task abruptly (simulating external cancellation).
    handle_task1.abort();
    let join_res = handle_task1.await;
    assert!(join_res.is_err() && join_res.unwrap_err().is_cancelled());

    // RAII drop guard must have synchronously unregistered from peers and downloader.
    assert!(pm.peers.peer(&p1.id).is_none());
    assert!(!downloader_has(&pm, &p1.id));

    // Immediate reconnect with the same peer ID must succeed cleanly.
    let rw2 = GatedStatusRw::new();
    let p2 = Arc::new(Peer::new(
        1,
        1,
        StubP2pPeer::new(20),
        Arc::clone(&rw2) as Arc<dyn MsgReadWriter>,
    ));
    let pm_h2 = Arc::clone(&pm);
    let p2_h = Arc::clone(&p2);
    let handle_task2 = tokio::spawn(async move { pm_h2.handle(p2_h).await });

    timeout(Duration::from_secs(5), rw2.wait_reading())
        .await
        .expect("reconnect handshake did not start");
    rw2.release_handshake();
    await_admitted(&pm, &p2.id).await;
    assert!(pm.peers.peer(&p2.id).is_some());
    assert!(downloader_has(&pm, &p2.id));

    rw2.release_hold();
    let _ = timeout(Duration::from_secs(5), handle_task2)
        .await
        .expect("reconnect handle did not exit");
    assert!(pm.peers.peer(&p2.id).is_none());
    pm.stop().await;
}

/// `create_momentum` when `add_momentum_transaction` returns `CanonicalStateUncertain`: the chain
/// tells the node. The pool takes no more blocks by then.
#[tokio::test]
async fn broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain() {
    let fatals = create_momentum_that_fails(true).await;
    assert_eq!(
        fatals.len(),
        1,
        "the node must be told of a CanonicalStateUncertain"
    );
    let (msg, err, halted) = &fatals[0];
    assert!(halted, "blocks are still admitted");
    assert_eq!(msg, "the chain could not be stored, can't continue");
    assert!(err.is_canonical_state_uncertain());
}

/// An own momentum enforcing a spork this node does not implement stops the node
/// (go-zenon-v1 `isFatalChainError`).
#[tokio::test]
async fn broadcaster_create_momentum_calls_fatal_on_unimplemented_active_spork() {
    let fatals = create_momentum_that_fails(false).await;
    assert_eq!(fatals.len(), 1, "the node must stop");
    let (msg, err, _) = &fatals[0];
    assert!(msg.contains("unimplemented spork"));
    assert!(err.is_unimplemented_spork(), "got {err}");
}

/// Creates a momentum that can't be committed and returns what the node was told, each time
/// with whether the pool refused all blocks by then. It enforces an unimplemented spork, or, if
/// `uncertain`, fails once it is staged, on a store that can't take it back.
async fn create_momentum_that_fails(uncertain: bool) -> Vec<(String, ProtocolError, bool)> {
    use std::sync::atomic::AtomicUsize;
    use zenon_abi::definition::Spork;
    use zenon_common::types::SPORK_CONTRACT;
    use zenon_store::{
        FlushPolicy, HeightLog, HeightLogConfig, MemEngine, StateBackend, StateSnapshot,
        StoreError, WriteBatch,
    };

    struct FaultBackend {
        inner: MemEngine,
        commit_calls: AtomicUsize,
        fail_on_call: AtomicUsize,
    }
    impl StateBackend for FaultBackend {
        fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
            self.inner.snapshot()
        }
        fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
            let call = self.commit_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let fail_at = self.fail_on_call.load(Ordering::SeqCst);
            if fail_at != 0 && call == fail_at {
                return Err(StoreError::Io(std::io::Error::other(
                    "injected rollback io",
                )));
            }
            self.inner.commit_batch(batch)
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "zenon-proto-bcast-fatal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let backend = Arc::new(FaultBackend {
        inner: MemEngine::new(),
        commit_calls: AtomicUsize::new(0),
        fail_on_call: AtomicUsize::new(0),
    });
    let hlog = Arc::new(HeightLog::open_with(&dir, HeightLogConfig::default()).unwrap());
    let cfg = StoreConfig {
        hot_cache_bytes: 64 * 1024,
        flush_policy: FlushPolicy {
            max_count: 1,
            ..FlushPolicy::default()
        },
        ..StoreConfig::default()
    };
    let store = VersionedStore::from_parts_in_dir(
        Arc::clone(&backend) as Arc<dyn StateBackend>,
        hlog,
        None,
        cfg,
    )
    .expect("fault store");

    let genesis_cfg = zenon_genesis::mock::embedded_genesis();
    let params = Arc::new(
        zenon_common::params::ProtocolParams::default()
            .with_spork_address(genesis_cfg.spork_address),
    );
    let genesis = zenon_genesis::new_genesis_with_params(genesis_cfg, Arc::clone(&params));
    let real_chain = zenon_chain::Chain::with_params(store, "mem", false, Some(genesis), params);
    real_chain.init().expect("chain init");
    real_chain.start().expect("chain start");

    let f1 = real_chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();
    let mut patch2 = Patch::new();
    if !uncertain {
        // Height 2 carries an unimplemented spork enforced from height 3 on.
        let mut spork_kv = zenon_common::storage::MemKv::new();
        let mut spork_acc = zenon_chain::account::AccountStore::new(SPORK_CONTRACT, &mut spork_kv);
        {
            let mut s = spork_acc.storage_mut();
            Spork {
                id: Hash::new(b"bcast-unimplemented-spork"),
                name: "unimpl".into(),
                description: "unimpl".into(),
                activated: true,
                enforcement_height: 3,
            }
            .save(&mut s)
            .unwrap();
        }
        let mut spork_prefix = Vec::with_capacity(21);
        spork_prefix.push(0x03);
        spork_prefix.extend_from_slice(SPORK_CONTRACT.bytes());
        for item in zenon_common::storage::KvRead::iter_prefix(&spork_kv, &[]).unwrap() {
            let (k, v) = item.unwrap();
            let mut full_k = spork_prefix.clone();
            full_k.extend_from_slice(&k);
            patch2.put(&full_k, &v);
        }
    }
    let mut m2 = Momentum {
        version: 1,
        chain_identifier: real_chain.chain_identifier(),
        previous_hash: f1.hash,
        height: 2,
        timestamp_unix: f1.timestamp_unix + 10,
        changes_hash: patch2.hash(),
        ..Default::default()
    };
    m2.hash = m2.compute_hash();
    let insert = real_chain.acquire_insert("seed h2");
    real_chain
        .add_momentum_transaction(
            &insert,
            MomentumTransaction::new(m2.clone(), patch2.clone()),
        )
        .expect("h2");
    real_chain
        .update_cache(
            &insert,
            &DetailedMomentum::new(m2.clone(), Vec::new()),
            Some(&patch2),
        )
        .expect("cache h2");
    drop(insert);
    real_chain.drain_storage().unwrap();

    if uncertain {
        // Give the timestamp index a later time for h=2 than the momentum itself carries, so h=3
        // is staged and then fails its index update.
        let index = real_chain.timestamp_index();
        index.truncate_to_id(f1.identifier());
        index
            .push_with_hash(m2.identifier(), u32::MAX.into())
            .unwrap();

        // 1st commit_batch (h=3 stage flush) succeeds; the 2nd one, from the rollback's pop_to(2),
        // fails -> CanonicalStateUncertain!
        let cur = backend.commit_calls.load(Ordering::SeqCst);
        backend.fail_on_call.store(cur + 2, Ordering::SeqCst);
    }

    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    let fatals = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L6));
    let recorded = Arc::clone(&fatals);
    let pool = real_chain.account_pool();
    let fatal: crate::FatalHandler = Arc::new(move |msg, err| {
        let halted = pool.admission_halted_error().is_some();
        recorded.lock().push((msg.to_string(), err.clone(), halted));
    });
    let told = Arc::clone(&fatal);
    real_chain.on_halt(move |msg, err| told(msg, &ProtocolError::from(err)));
    let b = new_broadcaster_with_fatal(Arc::clone(&real_chain), Arc::clone(&pm), fatal);

    let mut m3 = Momentum {
        version: 1,
        chain_identifier: real_chain.chain_identifier(),
        previous_hash: m2.hash,
        height: 3,
        timestamp_unix: m2.timestamp_unix + 10,
        changes_hash: Patch::new().hash(),
        ..Default::default()
    };
    m3.hash = m3.compute_hash();
    b.create_momentum(&|_| Some(empty_momentum(&m3)));

    pm.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
    let fatals = std::mem::take(&mut *fatals.lock());
    fatals
}

/// A running manager on a clock that stands still, so a session with a silent peer goes on until
/// that peer leaves.
async fn manager_with_silent_session() -> (Arc<ProtocolManager>, Arc<ReadinessBridge>, Arc<Peer>) {
    let clock = SteppedClock::new();
    let (pm, bridge) = crate::tests::new_readiness_manager(1, 10, &clock);
    let peer = new_stub_peer(41);
    peer.set_td(20);
    pm.admit(&peer).expect("admit");
    pm.start();
    wait_until("a session", || pm.downloader.synchronising()).await;
    (pm, bridge, peer)
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("{what} did not happen");
}

/// Binds Stage-5 `drain_storage()` at end of a download session (`sync.rs`).
#[tokio::test(start_paused = true)]
async fn sync_session_end_calls_drain_storage() {
    let (pm, bridge, peer) = manager_with_silent_session().await;
    let drains = || bridge.drain_calls.load(Ordering::SeqCst);
    assert_eq!(drains(), 0);
    let start = tokio::time::Instant::now();
    pm.remove_peer(&peer.id);
    wait_until("a drain at the end of the session", || drains() == 1).await;
    assert!(!pm.downloader.synchronising());
    assert!(start.elapsed() < IDLE_DRAIN_CYCLE);
    pm.stop().await;
}

/// Carry-over: the idle tick must NOT drain Stage-5 storage while a download session is
/// synchronising (the `synchronising()` guard in `sync.rs`), and drains once idle.
#[tokio::test(start_paused = true)]
async fn syncer_idle_tick_skips_drain_while_synchronising() {
    let (pm, bridge, peer) = manager_with_silent_session().await;
    let drains = || bridge.drain_calls.load(Ordering::SeqCst);
    tokio::time::sleep(3 * IDLE_DRAIN_CYCLE + Duration::from_millis(50)).await;
    assert!(pm.downloader.synchronising());
    assert_eq!(drains(), 0, "drained while a session is synchronising");

    pm.remove_peer(&peer.id);
    wait_until("the end of the session", || drains() == 1).await;
    tokio::time::sleep(IDLE_DRAIN_CYCLE + Duration::from_millis(50)).await;
    wait_until("a drain on an idle tick", || drains() >= 2).await;
    pm.stop().await;
}

/// Nothing can be imported or stored any more once the chain is halted, so neither loop goes on.
#[tokio::test(start_paused = true)]
async fn the_sync_ends_with_a_halted_chain() {
    let (pm, bridge, peer) = manager_with_silent_session().await;
    let drains = || bridge.drain_calls.load(Ordering::SeqCst);
    bridge.halted.store(true, Ordering::SeqCst);
    pm.remove_peer(&peer.id);
    wait_until("the end of the session", || drains() == 1).await;

    let peer = new_stub_peer(42);
    peer.set_td(20);
    pm.admit(&peer).expect("admit");
    for _ in 0..10 {
        tokio::time::sleep(IDLE_DRAIN_CYCLE).await;
        assert!(!pm.downloader.synchronising(), "a session on a dead chain");
    }
    assert_eq!(drains(), 2, "one for the session, one for the idle loop");
    pm.stop().await;
}

/// The chain has said by then why it is halted.
#[test]
fn the_stop_does_not_warn_of_a_halted_chain() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ((), logs) = SaveLogs::of(|| {
        runtime.block_on(async {
            let (pm, bridge) = crate::tests::new_readiness_manager(1, 10, &SteppedClock::new());
            pm.start();
            bridge.halted.store(true, Ordering::SeqCst);
            pm.stop().await;
            assert_eq!(bridge.drain_calls.load(Ordering::SeqCst), 1);
        });
    });
    assert!(logs.contains("Protocol handler stopped"), "{logs}");
    assert!(!logs.contains("disk full"), "{logs}");
}

/// Binds Stage-5 `drain_storage()` on idle ticks (`sync.rs`).
#[tokio::test(start_paused = true)]
async fn syncer_idle_tick_calls_drain_storage() {
    let clock = SteppedClock::new();
    let (pm, bridge) = crate::tests::new_readiness_manager(1, 10, &clock);
    let drains = || bridge.drain_calls.load(Ordering::SeqCst);
    pm.start();
    tokio::time::sleep(IDLE_DRAIN_CYCLE - Duration::from_millis(50)).await;
    assert_eq!(drains(), 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    wait_until("a drain on an idle tick", || drains() >= 1).await;
    pm.stop().await;
}
