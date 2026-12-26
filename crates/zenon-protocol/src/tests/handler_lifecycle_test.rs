//! Port of `handler_admission_test.go`, `handler_announce_test.go`,
//! `handler_stop_test.go`, `fetcher_relay_test.go`, the two ProtocolManager
//! tests in `sidechain_rejection_test.go`, plus `broadcaster.rs` unit tests.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;
use tokio::time::{timeout, Duration};
use zenon_chain::Genesis;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::{Hash, HashHeight};
use zenon_nom::{
    AccountBlock, AccountBlockTransaction, DetailedMomentum, Momentum, MomentumTransaction,
};
use zenon_p2p::{BoxFuture, DiscReason, Msg, MsgReadWriter, MsgReader, MsgWriter, P2pError};
use zenon_store::{Patch, StoreConfig, VersionedStore};
use zenon_vm::verifier::VerifierError;

use crate::broadcaster::new_broadcaster_with_fatal;
use crate::clock::{tokio_now, SteppedClock};
use crate::error::{Error, ProtocolError};
use crate::fetcher::{Fetcher, FetcherConfig};
use crate::handler::ProtocolManager;
use crate::interfaces::{Broadcaster, ChainBridge, ChainManager, InsertChainResult, TxPool};
use crate::peer::Peer;
use crate::protocol::{StatusData, STATUS_MSG};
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
    assert!(matches!(err, ProtocolError::ShuttingDown));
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
        ProtocolError::side_chain_rejected(
            HashHeight {
                height: 5,
                hash: hash_of(5),
            },
            Error::from(VerifierError::MSignatureInvalid),
        ),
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
    b.create_momentum(
        MomentumTransaction::new(m2.clone(), Patch::new()),
        DetailedMomentum::new(m2.clone(), Vec::new()),
    );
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
    b.create_momentum(
        MomentumTransaction::new(bad_m.clone(), Patch::new()),
        DetailedMomentum::new(bad_m, Vec::new()),
    );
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
    b.create_account_block(AccountBlockTransaction::new(ab.clone(), Patch::new()))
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
    b.create_momentum(
        MomentumTransaction::new(m3.clone(), Patch::new()),
        DetailedMomentum::new(m3, Vec::new()),
    );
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
        fn add_account_blocks(&self, blocks: &[AccountBlock]) -> Result<(), Error> {
            let mut g = self.added_txs.lock();
            for b in blocks {
                g.push(b.hash);
            }
            self.tx_notify.notify_one();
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

/// Binds `(self.fatal)` in `broadcaster.rs` (`create_momentum` when `add_momentum_transaction`
/// returns `CanonicalStateUncertain`).
#[tokio::test]
async fn broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain() {
    let fatals = create_momentum_past_unimplemented_spork(true).await;
    assert_eq!(
        fatals.len(),
        1,
        "BroadcasterImpl::create_momentum must invoke fatal on CanonicalStateUncertain"
    );
    let (msg, err) = &fatals[0];
    assert!(msg.contains("canonical chain state uncertain"));
    assert!(err.is_canonical_state_uncertain());
}

/// An own momentum enforcing a spork this node does not implement stops the node
/// (go-zenon-v1 `isFatalChainError`).
#[tokio::test]
async fn broadcaster_create_momentum_calls_fatal_on_unimplemented_active_spork() {
    let fatals = create_momentum_past_unimplemented_spork(false).await;
    assert_eq!(fatals.len(), 1, "the node must stop");
    let (msg, err) = &fatals[0];
    assert!(msg.contains("unimplemented spork"));
    assert!(err.is_unimplemented_spork(), "got {err}");
}

/// Creates a momentum that enforces an unimplemented spork, on a store whose rollback fails if
/// `fail_rollback`, and returns the calls of the fatal handler.
async fn create_momentum_past_unimplemented_spork(
    fail_rollback: bool,
) -> Vec<(String, ProtocolError)> {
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

    // Seed height 2 carrying an unimplemented spork with enforcement_height == 3.
    let f1 = real_chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_frontier_momentum()
        .unwrap()
        .unwrap();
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
    let mut patch2 = Patch::new();
    for item in zenon_common::storage::KvRead::iter_prefix(&spork_kv, &[]).unwrap() {
        let (k, v) = item.unwrap();
        let mut full_k = spork_prefix.clone();
        full_k.extend_from_slice(&k);
        patch2.put(&full_k, &v);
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

    if fail_rollback {
        // Arm FaultBackend: 1st commit_batch (h=3 stage flush) succeeds, post-stage unimplemented
        // spork check triggers rollback pop_to(2) -> 2nd commit_batch fails -> CanonicalStateUncertain!
        let cur = backend.commit_calls.load(Ordering::SeqCst);
        backend.fail_on_call.store(cur + 2, Ordering::SeqCst);
    }

    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    let fatals = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L6));
    let recorded = Arc::clone(&fatals);
    let b = new_broadcaster_with_fatal(
        Arc::clone(&real_chain),
        Arc::clone(&pm),
        Arc::new(move |msg, err| {
            recorded.lock().push((msg.to_string(), err.clone()));
        }),
    );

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
    b.create_momentum(
        MomentumTransaction::new(m3.clone(), Patch::new()),
        DetailedMomentum::new(m3, Vec::new()),
    );

    pm.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
    let fatals = std::mem::take(&mut *fatals.lock());
    fatals
}

/// Binds Stage-5 `drain_storage()` at end of a download session (`sync.rs`).
#[tokio::test]
async fn sync_session_end_calls_drain_storage() {
    let clock = SteppedClock::new();
    let (pm, bridge) = crate::tests::new_readiness_manager(1, 10, &clock);
    let peer = crate::tests::add_peer(&pm, 41, 20);
    *pm.downloader.inner.synchronise_mock.lock() = Some(Box::new(|_, _| Ok(())));

    assert_eq!(bridge.drain_calls.load(Ordering::SeqCst), 0);
    pm.synchronise(Some(peer)).await;
    assert_eq!(
        bridge.drain_calls.load(Ordering::SeqCst),
        1,
        "synchronise must drain Stage-5 storage once session imports settle"
    );
    pm.stop().await;
}

/// Carry-over: the idle `force_sync` tick must NOT drain Stage-5 storage while a download
/// session is synchronising (the `synchronising()` guard in `sync.rs`), and drains once idle.
#[tokio::test(start_paused = true)]
async fn syncer_idle_tick_skips_drain_while_synchronising() {
    let clock = SteppedClock::new();
    let (pm, bridge) = crate::tests::new_readiness_manager(1, 10, &clock);
    pm.downloader.inner.synchronising.store(1, Ordering::SeqCst);
    assert!(pm.downloader.synchronising());
    pm.start();
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    for _ in 0..3 {
        tokio::time::advance(crate::sync::FORCE_SYNC_CYCLE + Duration::from_millis(50)).await;
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
    }
    std::thread::sleep(Duration::from_millis(20));
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        bridge.drain_calls.load(Ordering::SeqCst),
        0,
        "force_sync tick must not drain while a session is synchronising"
    );

    pm.downloader.inner.synchronising.store(0, Ordering::SeqCst);
    tokio::time::advance(crate::sync::FORCE_SYNC_CYCLE + Duration::from_millis(50)).await;
    for _ in 0..64 {
        if bridge.drain_calls.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        bridge.drain_calls.load(Ordering::SeqCst) >= 1,
        "idle force_sync tick must drain once the session ended"
    );
    pm.stop().await;
}

/// Binds Stage-5 `drain_storage()` on idle `force_sync` ticks (`sync.rs`).
#[tokio::test(start_paused = true)]
async fn syncer_idle_tick_calls_drain_storage() {
    let clock = SteppedClock::new();
    let (pm, bridge) = crate::tests::new_readiness_manager(1, 10, &clock);
    pm.start();
    // Let the spawned `syncer` task initialize its `force_sync` interval before advancing virtual time.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    assert_eq!(bridge.drain_calls.load(Ordering::SeqCst), 0);
    tokio::time::advance(crate::sync::FORCE_SYNC_CYCLE + Duration::from_millis(50)).await;
    for _ in 0..64 {
        if bridge.drain_calls.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        bridge.drain_calls.load(Ordering::SeqCst) >= 1,
        "idle syncer force_sync tick must drain Stage-5 storage"
    );
    pm.stop().await;
}
