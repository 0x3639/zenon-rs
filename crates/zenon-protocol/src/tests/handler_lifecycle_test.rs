//! Port of `handler_admission_test.go`, `handler_announce_test.go`,
//! `handler_stop_test.go`, `fetcher_relay_test.go`, the two ProtocolManager
//! tests in `sidechain_rejection_test.go`, plus `broadcaster.rs` unit tests.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use alloy_rlp::Encodable;
use bytes::Bytes;
use futures::future::BoxFuture;
use tokio::sync::Notify;
use tokio::time::{timeout, Duration};
use zenon_chain::account_pool::UncommittedSnapshot;
use zenon_chain::momentum_pool::RemovedMomentum;
use zenon_chain::store::{Account, Cache, Genesis, Momentum as MomentumStore};
use zenon_chain::{
    AccountPool, Chain, ChainCache, ChainError, InsertGuard, MomentumEventListener,
    MomentumEventManager, MomentumPool,
};
use zenon_common::db::Patch;
use zenon_common::types::{Address, Hash, HashHeight};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
};
use zenon_p2p::{Msg, MsgReadWriter, MsgReader, MsgWriter, P2pError};
use zenon_vm::verifier::VerifierError;

use crate::broadcaster::new_broadcaster_with_fatal;
use crate::clock::SteppedClock;
use crate::error::Error;
use crate::handler::{ProtocolManager, ERR_SHUTTING_DOWN};
use crate::interfaces::{Broadcaster, ChainBridge, ChainManager, InsertChainResult, TxPool};
use crate::peer::Peer;
use crate::protocol::{StatusData, STATUS_MSG};
use crate::quarantine::ERR_PEER_QUARANTINED;
use crate::sidechain_rejection::SideChainRejected;
use crate::tests::{hash_of, new_stub_peer, StubChainBridge, StubP2pPeer};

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
    assert!(pm.try_recv_new_peer().is_none());
}

// --- handler_announce_test.go ------------------------------------------------

/// `TestAnnouncePeerReturnsAfterStop`.
#[tokio::test]
async fn announce_peer_returns_after_stop() {
    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    // Fill buffer (cap 1) while syncer is not running, then stop.
    pm.announce_peer(new_stub_peer(1))
        .await
        .expect("first announce fills buffer");
    pm.stop().await;

    let res = timeout(Duration::from_secs(5), pm.announce_peer(new_stub_peer(2)))
        .await
        .expect("announce_peer blocked after stop");
    let err = res.expect_err("announce_peer returned Ok after stop");
    assert!(err.is(&ERR_SHUTTING_DOWN));
}

/// `TestAnnouncePeerQueuesWhileRunning`.
#[tokio::test]
async fn announce_peer_queues_while_running() {
    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    let p = new_stub_peer(1);
    pm.announce_peer(Arc::clone(&p)).await.expect("announce");
    let got = pm.try_recv_new_peer().expect("peer was not queued");
    assert!(Arc::ptr_eq(&got, &p));
    pm.stop().await;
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
    pm.reject_peer(&p.id, &Error::msg("other failure"));
    assert!(!pm.quarantined(&p.id));
    assert!(pm.peers.peer(&p.id).is_some());

    // SideChainRejected quarantines and removes.
    let rejected = Error::wrap(
        Error::new(SideChainRejected {
            momentum: HashHeight {
                height: 5,
                hash: hash_of(5),
            },
            cause: Error::from(VerifierError::MSignatureInvalid),
        }),
        "Block import failed",
    );
    pm.reject_peer(&p.id, &rejected);
    assert!(pm.quarantined(&p.id));
    assert!(pm.peers.peer(&p.id).is_none());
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
    assert!(err.is(&ERR_PEER_QUARANTINED));
    assert!(pm.peers.peer(&p.id).is_none());

    // After the quarantine period elapses, handle proceeds past the quarantine
    // gate (failing only at the stub rw handshake, not with ERR_PEER_QUARANTINED).
    clock.advance(crate::quarantine::PEER_QUARANTINE_PERIOD);
    let err2 = pm
        .handle(Arc::clone(&p))
        .await
        .expect_err("stub rw fails handshake");
    assert!(
        !err2.is(&ERR_PEER_QUARANTINED),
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
    status: Bytes,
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
        let mut buf = Vec::with_capacity(s.length());
        s.encode(&mut buf);
        Arc::new(Self {
            reading: Notify::new(),
            release: Notify::new(),
            hold: Notify::new(),
            reading_set: AtomicBool::new(false),
            released: AtomicBool::new(false),
            held_done: AtomicBool::new(false),
            served: AtomicBool::new(false),
            status: Bytes::from(buf),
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
    pm.downloader.unregister_peer(id).is_ok()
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
        Error::new(SideChainRejected {
            momentum: HashHeight {
                height: 9,
                hash: hash_of(9),
            },
            cause: Error::from(VerifierError::MChangesHashInvalid),
        }),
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
    assert!(err.is(&ERR_PEER_QUARANTINED));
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
        Error::new(SideChainRejected {
            momentum: HashHeight {
                height: 12,
                hash: hash_of(12),
            },
            cause: Error::from(VerifierError::MSignatureInvalid),
        }),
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
    fn add_account_blocks(&self, _blocks: &[AccountBlock]) -> Result<(), Error> {
        Ok(())
    }
    fn get_transactions(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
}

impl ChainManager for RelayStub {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn get_block(&self, hash: Hash) -> Option<Arc<DetailedMomentum>> {
        if hash == self.parent.hash {
            Some(Arc::new(DetailedMomentum::new(
                self.parent.clone(),
                Vec::new(),
            )))
        } else {
            None
        }
    }
    fn get_block_by_number(&self, _num: u64) -> Result<Option<Momentum>, Error> {
        Ok(None)
    }
    fn current_block(&self) -> Momentum {
        self.parent.clone()
    }
    fn status(&self) -> (u64, Hash, Hash) {
        (0, Hash::ZERO, Hash::ZERO)
    }
    fn insert_chain(&self, momentums: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        self.inserted_flag.store(true, Ordering::SeqCst);
        self.inserted.notify_waiters();
        let rejected = Error::wrap(
            Error::new(SideChainRejected {
                momentum: momentums[0].momentum.identifier(),
                cause: Error::from(VerifierError::MSignatureInvalid),
            }),
            "Block import failed",
        );
        (0, Some(rejected))
    }
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        (0, false, None)
    }
    fn verify_momentum(&self, _detailed: &DetailedMomentum) -> Result<(), Error> {
        Ok(())
    }
}

/// `TestFetcherVerdictDoesNotQuarantineRelayer`.
#[tokio::test]
async fn fetcher_verdict_does_not_quarantine_relayer() {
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

    pm.fetcher.start();
    pm.fetcher
        .enqueue(
            &relayer.id,
            Arc::new(DetailedMomentum::new(block, Vec::new())),
        )
        .await
        .unwrap();

    timeout(Duration::from_secs(10), async {
        while !stub.inserted_flag.load(Ordering::SeqCst) {
            stub.inserted.notified().await;
        }
    })
    .await
    .expect("fetcher did not import momentum within 10s");

    pm.fetcher.stop().await;
    assert!(!pm.quarantined(&relayer.id));
    assert!(pm.peers.peer(&relayer.id).is_some());
    pm.stop().await;
}

// --- broadcaster.rs unit tests -----------------------------------------------

struct MockBroadcasterChain {
    inner: Arc<zenon_chain::ChainImpl>,
    order: parking_lot::Mutex<Vec<&'static str>>,
    add_err: parking_lot::Mutex<Option<ChainError>>,
    rollback_cache_err: parking_lot::Mutex<Option<ChainError>>,
}

impl MockBroadcasterChain {
    fn new(
        inner: Arc<zenon_chain::ChainImpl>,
        add_err: Option<ChainError>,
        rollback_cache_err: Option<ChainError>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            order: parking_lot::Mutex::new(Vec::new()),
            add_err: parking_lot::Mutex::new(add_err),
            rollback_cache_err: parking_lot::Mutex::new(rollback_cache_err),
        })
    }
}

impl Genesis for MockBroadcasterChain {
    fn chain_identifier(&self) -> u64 {
        self.inner.chain_identifier()
    }
    fn get_genesis_momentum(&self) -> Momentum {
        self.inner.get_genesis_momentum()
    }
    fn get_genesis_transaction(&self) -> MomentumTransaction {
        self.inner.get_genesis_transaction()
    }
    fn is_genesis_momentum(&self, hash: Hash) -> bool {
        self.inner.is_genesis_momentum(hash)
    }
    fn get_spork_address(&self) -> Option<Address> {
        self.inner.get_spork_address()
    }
}

impl AccountPool for MockBroadcasterChain {
    fn add_account_block_transaction(
        &self,
        _g: &InsertGuard<'_>,
        _tx: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        self.order.lock().push("add_ab");
        Ok(())
    }
    fn force_add_account_block_transaction(
        &self,
        _g: &InsertGuard<'_>,
        _tx: AccountBlockTransaction,
    ) -> Result<(), ChainError> {
        Ok(())
    }
    fn get_patch(&self, _addr: Address, _id: HashHeight) -> Option<Patch> {
        None
    }
    fn get_account_store(&self, _addr: Address, _id: HashHeight) -> Option<Arc<dyn Account>> {
        None
    }
    fn get_frontier_account_store(&self, addr: Address) -> Arc<dyn Account> {
        self.inner.get_frontier_account_store(addr)
    }
    fn get_new_momentum_content(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
    fn get_all_uncommitted_account_blocks(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
    fn get_uncommitted_account_blocks_by_address(&self, _addr: Address) -> Vec<AccountBlock> {
        Vec::new()
    }
    fn snapshot_uncommitted(&self, g: &InsertGuard<'_>, addrs: &[Address]) -> UncommittedSnapshot {
        self.inner.snapshot_uncommitted(g, addrs)
    }
    fn restore_uncommitted(
        &self,
        _g: &InsertGuard<'_>,
        _s: Option<UncommittedSnapshot>,
    ) -> Result<(), ChainError> {
        Ok(())
    }
}

impl MomentumPool for MockBroadcasterChain {
    fn capture_branch_above(
        &self,
        _g: &InsertGuard<'_>,
        _id: HashHeight,
    ) -> Result<Vec<RemovedMomentum>, ChainError> {
        Ok(Vec::new())
    }
    fn add_momentum_transaction(
        &self,
        _g: &InsertGuard<'_>,
        _tx: MomentumTransaction,
    ) -> Result<(), ChainError> {
        self.order.lock().push("add_momentum");
        if let Some(err) = self.add_err.lock().take() {
            return Err(err);
        }
        Ok(())
    }
    fn rollback_to(&self, _g: &InsertGuard<'_>, _id: HashHeight) -> Result<(), ChainError> {
        Ok(())
    }
    fn get_frontier_momentum_store(&self) -> Option<Arc<dyn MomentumStore>> {
        None
    }
    fn get_momentum_store(&self, _id: HashHeight) -> Option<Arc<dyn MomentumStore>> {
        None
    }
}

impl MomentumEventManager for MockBroadcasterChain {
    fn register(&self, _l: Arc<dyn MomentumEventListener>) {}
    fn unregister(&self, _l: &Arc<dyn MomentumEventListener>) {}
}

impl ChainCache for MockBroadcasterChain {
    fn update_cache(
        &self,
        _g: &InsertGuard<'_>,
        _d: &DetailedMomentum,
        _c: Option<&Patch>,
    ) -> Result<(), ChainError> {
        self.order.lock().push("update_cache");
        Ok(())
    }
    fn rollback_cache_to(&self, _g: &InsertGuard<'_>, _id: HashHeight) -> Result<(), ChainError> {
        self.order.lock().push("rollback_cache");
        if let Some(err) = self.rollback_cache_err.lock().take() {
            return Err(err);
        }
        Ok(())
    }
    fn get_cache_store(&self, _id: HashHeight) -> Option<Arc<dyn Cache>> {
        None
    }
    fn get_frontier_cache_store(&self) -> Option<Arc<dyn Cache>> {
        None
    }
}

impl Chain for MockBroadcasterChain {
    fn init(&self) -> Result<(), ChainError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ChainError> {
        Ok(())
    }
    fn stop(&self) -> Result<(), ChainError> {
        Ok(())
    }
    fn acquire_insert(&self, reason: &str) -> InsertGuard<'_> {
        self.inner.acquire_insert(reason)
    }
}

/// Verifies `BroadcasterImpl::create_momentum` runs `UpdateCache` BEFORE
/// `AddMomentumTransaction`, rolls back cache on normal error, and invokes
/// `FatalHandler` on `CanonicalStateUncertain` and on failed cache rollback.
#[tokio::test]
async fn broadcaster_cache_first_and_fail_closed_semantics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mem_db = zenon_common::db::new_mem_db_manager(zenon_common::db::new_mem_db());
    let cache_mgr =
        zenon_chain::cache::storage::CacheDbManager::open(dir.path()).expect("cache manager");
    let real_chain = zenon_chain::new_chain(mem_db, cache_mgr, None);

    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));

    let mk_tx = || {
        let mut m = Momentum {
            height: 2,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        (
            MomentumTransaction::new(m.clone(), Patch::new()),
            DetailedMomentum::new(m, Vec::new()),
        )
    };

    // 1. Normal add error: update_cache -> add_momentum -> rollback_cache, fatal NOT called.
    {
        let mock = MockBroadcasterChain::new(
            Arc::clone(&real_chain),
            Some(ChainError::Other("transient".into())),
            None,
        );
        let fatal = Arc::new(AtomicBool::new(false));
        let f_c = Arc::clone(&fatal);
        let b = new_broadcaster_with_fatal(
            Arc::clone(&mock) as Arc<dyn Chain>,
            Arc::clone(&pm),
            Arc::new(move |_, _| f_c.store(true, Ordering::SeqCst)),
        );
        let (tx, dm) = mk_tx();
        b.create_momentum(tx, dm);
        assert_eq!(
            *mock.order.lock(),
            vec!["update_cache", "add_momentum", "rollback_cache"]
        );
        assert!(!fatal.load(Ordering::SeqCst));
    }

    // 2. CanonicalStateUncertain: update_cache -> add_momentum -> fatal (no rollback_cache).
    {
        let mock = MockBroadcasterChain::new(
            Arc::clone(&real_chain),
            Some(ChainError::CanonicalStateUncertain {
                cause: Box::new(ChainError::Other("unimplemented spork".into())),
                rollback_err: Box::new(ChainError::Other("io".into())),
            }),
            None,
        );
        let fatal = Arc::new(AtomicBool::new(false));
        let f_c = Arc::clone(&fatal);
        let b = new_broadcaster_with_fatal(
            Arc::clone(&mock) as Arc<dyn Chain>,
            Arc::clone(&pm),
            Arc::new(move |_, _| f_c.store(true, Ordering::SeqCst)),
        );
        let (tx, dm) = mk_tx();
        b.create_momentum(tx, dm);
        assert_eq!(*mock.order.lock(), vec!["update_cache", "add_momentum"]);
        assert!(fatal.load(Ordering::SeqCst));
    }

    // 3. Cache rollback failure after normal add error -> fatal invoked.
    {
        let mock = MockBroadcasterChain::new(
            Arc::clone(&real_chain),
            Some(ChainError::Other("add failed".into())),
            Some(ChainError::Other("cache rollback failed".into())),
        );
        let fatal = Arc::new(AtomicBool::new(false));
        let f_c = Arc::clone(&fatal);
        let b = new_broadcaster_with_fatal(
            Arc::clone(&mock) as Arc<dyn Chain>,
            Arc::clone(&pm),
            Arc::new(move |_, _| f_c.store(true, Ordering::SeqCst)),
        );
        let (tx, dm) = mk_tx();
        b.create_momentum(tx, dm);
        assert_eq!(
            *mock.order.lock(),
            vec!["update_cache", "add_momentum", "rollback_cache"]
        );
        assert!(fatal.load(Ordering::SeqCst));
    }

    // 4. CreateAccountBlock inserts and succeeds.
    {
        let mock = MockBroadcasterChain::new(Arc::clone(&real_chain), None, None);
        let b = new_broadcaster_with_fatal(
            Arc::clone(&mock) as Arc<dyn Chain>,
            Arc::clone(&pm),
            Arc::new(|_, _| panic!("unexpected fatal")),
        );
        assert!(!b.ready_to_produce());
        assert_eq!(b.sync_info().current_height, 0);
        let mut ab = AccountBlock {
            height: 1,
            ..Default::default()
        };
        ab.hash = ab.compute_hash();
        b.create_account_block(AccountBlockTransaction::new(ab, Patch::new()))
            .expect("create_account_block");
        assert_eq!(*mock.order.lock(), vec!["add_ab"]);
    }

    let _ = real_chain.stop();
    pm.stop().await;
}

// --- M3 / L1 / L2 regression tests -------------------------------------------

struct FatalRecorder {
    handler: crate::FatalHandler,
    recorded: Arc<parking_lot::Mutex<Option<(String, String)>>>,
    notify: Arc<Notify>,
}

fn make_fatal_recorder() -> FatalRecorder {
    let recorded = Arc::new(parking_lot::Mutex::new(None));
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
    let parent_dm = Arc::new(DetailedMomentum::new(parent.clone(), Vec::new()));

    let mut child = Momentum {
        height: 2,
        previous_hash: parent.hash,
        timestamp_unix: parent.timestamp_unix + 10,
        ..Default::default()
    };
    child.hash = child.compute_hash();

    let p_get = Arc::clone(&parent_dm);
    let fetcher = crate::fetcher::Fetcher::new_with_fatal(
        Arc::new(move |h| (h == p_get.momentum.hash).then(|| Arc::clone(&p_get))),
        Arc::new(|_| Ok(())),
        Arc::new(|_, _| {}),
        Arc::new(|| 1),
        Arc::new(|_| panic!("boom-fetcher-insert")),
        Arc::new(|_| {}),
        None,
        rec.handler,
    );
    fetcher.start();
    fetcher
        .enqueue("peer-1", Arc::new(DetailedMomentum::new(child, Vec::new())))
        .await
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

/// Regression test (M3): a panic inside `Downloader`'s `insert_chain` callback
/// invokes `FatalHandler` cleanly.
#[tokio::test]
async fn downloader_insert_chain_panic_invokes_fatal_handler() {
    let rec = make_fatal_recorder();

    let mut genesis = Momentum {
        height: 1,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    genesis.hash = genesis.compute_hash();
    let genesis_dm = Arc::new(DetailedMomentum::new(genesis.clone(), Vec::new()));

    let mut block2 = Momentum {
        height: 2,
        previous_hash: genesis.hash,
        timestamp_unix: genesis.timestamp_unix + 10,
        ..Default::default()
    };
    block2.hash = block2.compute_hash();
    let block2_dm = Arc::new(DetailedMomentum::new(block2.clone(), Vec::new()));

    let gen_hash = genesis.hash;
    let gen_get = Arc::clone(&genesis_dm);
    let gen_head = genesis.clone();

    let dl = crate::downloader::Downloader::with_config_and_fatal(
        crate::downloader::Config::default(),
        Arc::new(move |h| h == gen_hash),
        Arc::new(move |h| (h == gen_hash).then(|| Arc::clone(&gen_get))),
        Arc::new(move || gen_head.clone()),
        Arc::new(|_| panic!("boom-downloader-insert")),
        Arc::new(|_| {}),
        None,
        rec.handler,
    );

    let dl_abs = Arc::downgrade(&dl);
    let b2_hash = block2.hash;
    let abs: crate::downloader::AbsoluteHashFetcherFn = Arc::new(move |from, count| {
        let dl_weak = dl_abs.clone();
        // Reply in descending (newest-first) order as expected by Downloader.
        let mut hashes = Vec::new();
        if from <= 2 && count > 0 {
            let last = (from + count as u64 - 1).min(2);
            let start = from.max(1);
            for h in (start..=last).rev() {
                hashes.push(if h == 1 { gen_hash } else { b2_hash });
            }
        }
        Box::pin(async move {
            if let Some(dl) = dl_weak.upgrade() {
                let _ = dl.deliver_hashes("peer-1", hashes, None).await;
            }
            Ok(())
        })
    });

    let dl_blk = Arc::downgrade(&dl);
    let b2_c = Arc::clone(&block2_dm);
    let blk: crate::downloader::BlockFetcherFn = Arc::new(move |hashes| {
        let dl_weak = dl_blk.clone();
        let blocks: Vec<Arc<DetailedMomentum>> = hashes
            .iter()
            .filter(|&&h| h == b2_c.momentum.hash)
            .map(|_| Arc::clone(&b2_c))
            .collect();
        Box::pin(async move {
            if let Some(dl) = dl_weak.upgrade() {
                let _ = dl.deliver_blocks("peer-1", blocks, None).await;
            }
            Ok(())
        })
    });

    dl.register_peer(
        "peer-1",
        61,
        b2_hash,
        Arc::new(|_| Box::pin(async { Ok(()) })),
        abs,
        blk,
    )
    .unwrap();

    let _ = timeout(
        Duration::from_secs(10),
        dl.synchronise("peer-1", b2_hash, 2),
    )
    .await
    .expect("synchronise hung");

    timeout(Duration::from_secs(5), async {
        while rec.recorded.lock().is_none() {
            rec.notify.notified().await;
        }
    })
    .await
    .expect("fatal handler was not invoked on downloader insert panic");

    let (msg, err) = rec.recorded.lock().clone().unwrap();
    assert!(msg.contains("downloader"), "unexpected fatal msg: {msg}");
    assert!(
        err.contains("boom-downloader-insert"),
        "unexpected fatal err: {err}"
    );
    dl.terminate().await;
}

/// Regression test (M3): a panic inside `TxPool::add_account_blocks` on
/// `TX_MSG` invokes `FatalHandler`.
#[tokio::test]
async fn tx_msg_add_account_blocks_panic_invokes_fatal_handler() {
    struct PanicTxBridge;
    impl TxPool for PanicTxBridge {
        fn add_account_blocks(&self, _blocks: &[AccountBlock]) -> Result<(), Error> {
            panic!("boom-txpool-add");
        }
        fn get_transactions(&self) -> Vec<AccountBlock> {
            Vec::new()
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
        fn get_block(&self, _hash: Hash) -> Option<Arc<DetailedMomentum>> {
            None
        }
        fn get_block_by_number(&self, _num: u64) -> Result<Option<Momentum>, Error> {
            Ok(None)
        }
        fn current_block(&self) -> Momentum {
            Momentum::default()
        }
        fn status(&self) -> (u64, Hash, Hash) {
            (0, Hash::ZERO, Hash::ZERO)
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
        fn verify_momentum(&self, _detailed: &DetailedMomentum) -> Result<(), Error> {
            Ok(())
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
                Bytes::from(payload),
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

/// Regression test (L1): trailing bytes after the first RLP item are ignored
/// on `BLOCKS_MSG`, `NEW_BLOCK_MSG`, and `TX_MSG` (matching Go `rlp.Stream`).
#[tokio::test]
async fn trailing_rlp_bytes_ignored_on_blocks_new_block_and_tx_msgs() {
    struct TrailingBridge {
        parent: Momentum,
        inserted_dm: Notify,
        inserted_dm_flag: AtomicBool,
        added_txs: parking_lot::Mutex<Vec<Hash>>,
        tx_notify: Notify,
    }
    impl TxPool for TrailingBridge {
        fn add_account_blocks(&self, blocks: &[AccountBlock]) -> Result<(), Error> {
            let mut g = self.added_txs.lock();
            for b in blocks {
                g.push(b.hash);
            }
            self.tx_notify.notify_waiters();
            Ok(())
        }
        fn get_transactions(&self) -> Vec<AccountBlock> {
            Vec::new()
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
        fn get_block(&self, hash: Hash) -> Option<Arc<DetailedMomentum>> {
            (hash == self.parent.hash)
                .then(|| Arc::new(DetailedMomentum::new(self.parent.clone(), Vec::new())))
        }
        fn get_block_by_number(&self, _num: u64) -> Result<Option<Momentum>, Error> {
            Ok(None)
        }
        fn current_block(&self) -> Momentum {
            self.parent.clone()
        }
        fn status(&self) -> (u64, Hash, Hash) {
            (0, Hash::ZERO, Hash::ZERO)
        }
        fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
            self.inserted_dm_flag.store(true, Ordering::SeqCst);
            self.inserted_dm.notify_waiters();
            (0, None)
        }
        fn insert_chain_moved(
            &self,
            _chain: &[Arc<DetailedMomentum>],
        ) -> (usize, bool, Option<Error>) {
            (0, false, None)
        }
        fn verify_momentum(&self, _detailed: &DetailedMomentum) -> Result<(), Error> {
            Ok(())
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
        inserted_dm_flag: AtomicBool::new(false),
        added_txs: parking_lot::Mutex::new(Vec::new()),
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
                    .write_msg(Msg::with_declared_size(code, len, Bytes::from(raw)))
                    .await
                    .expect("write msg");
            });
            let res = pm_c.handle_msg(&p_c).await;
            send_t.await.unwrap();
            res
        }
    };

    // 1. BLOCKS_MSG: `[0xc0, 0x00]` and valid momentum list + trailing `0x00`.
    send_raw(crate::protocol::BLOCKS_MSG, vec![0xc0, 0x00])
        .await
        .expect("BLOCKS_MSG [0xc0, 0x00] should succeed");
    let mut blocks_payload =
        zenon_nom::encode_detailed_momentums(&[DetailedMomentum::new(child.clone(), Vec::new())])
            .unwrap();
    blocks_payload.push(0x00);
    send_raw(crate::protocol::BLOCKS_MSG, blocks_payload)
        .await
        .expect("BLOCKS_MSG with trailing 0x00 should succeed");

    // 2. NEW_BLOCK_MSG: valid DetailedMomentum + trailing `0x00` succeeds and imports;
    //    `[0xc0, 0x00]` still fails as an invalid DetailedMomentum (not trailing-byte error).
    let mut nb_payload =
        zenon_nom::encode_detailed_momentum(&DetailedMomentum::new(child.clone(), Vec::new()))
            .unwrap();
    nb_payload.push(0x00);
    send_raw(crate::protocol::NEW_BLOCK_MSG, nb_payload)
        .await
        .expect("NEW_BLOCK_MSG with trailing 0x00 should succeed");
    timeout(Duration::from_secs(5), async {
        while !bridge.inserted_dm_flag.load(Ordering::SeqCst) {
            bridge.inserted_dm.notified().await;
        }
    })
    .await
    .expect("NEW_BLOCK_MSG with trailing 0x00 was not imported");
    assert!(
        send_raw(crate::protocol::NEW_BLOCK_MSG, vec![0xc0, 0x00])
            .await
            .is_err(),
        "empty list is still not a valid DetailedMomentum"
    );

    // 3. TX_MSG: `[0xc0, 0x00]` and valid AccountBlock list + trailing `0x00`.
    send_raw(crate::protocol::TX_MSG, vec![0xc0, 0x00])
        .await
        .expect("TX_MSG [0xc0, 0x00] should succeed");
    let mut ab = AccountBlock {
        height: 1,
        ..Default::default()
    };
    ab.hash = ab.compute_hash();
    let ab_hash = ab.hash;
    let mut tx_payload = zenon_nom::encode_account_blocks(&[ab]).unwrap();
    tx_payload.push(0x00);
    send_raw(crate::protocol::TX_MSG, tx_payload)
        .await
        .expect("TX_MSG with trailing 0x00 should succeed");
    timeout(Duration::from_secs(5), async {
        while !bridge.added_txs.lock().contains(&ab_hash) {
            bridge.tx_notify.notified().await;
        }
    })
    .await
    .expect("TX_MSG with trailing 0x00 was not added to txpool");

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
