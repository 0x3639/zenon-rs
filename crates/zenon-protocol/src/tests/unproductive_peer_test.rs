//! Port of all 23 tests in `protocol/unproductive_peer_test.go`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;
use tokio::time::{timeout, Duration};
use zenon_common::types::Hash;
use zenon_nom::{encode_detailed_momentum, AccountBlock, DetailedMomentum, Momentum};
use zenon_p2p::{msg_pipe, Msg, MsgWriter};

use crate::clock::SteppedClock;
use crate::downloader::{
    AbsoluteHashFetcherFn, BlockFetcherFn, RelativeHashFetcherFn, ERR_BATCH_INCONCLUSIVE,
    MAX_HASH_FETCH,
};
use crate::error::Error;
use crate::handler::ProtocolManager;
use crate::interfaces::{ChainBridge, ChainManager, InsertChainResult, TxPool};
use crate::peer::{Peer, PeerSet};
use crate::protocol::{NEW_BLOCK_MSG, PROTOCOL_VERSIONS};
use crate::sync::{ChildAdmission, CHILD_ADMISSION_CAP, UNPRODUCTIVE_PEER_BACKOFF};
use crate::tests::{add_peer, new_readiness_manager, new_stub_peer, StubP2pPeer};

fn unknown_hash() -> Hash {
    let mut b = [0u8; 32];
    b[0] = 0xde;
    b[1] = 0xad;
    Hash::from_bytes(&b).unwrap()
}

fn send_new_block(
    app: Arc<zenon_p2p::MsgPipeRw>,
    dm: DetailedMomentum,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let raw = encode_detailed_momentum(&dm).expect("encode");
        let size = raw.len() as u32;
        app.write_msg(Msg::with_declared_size(
            NEW_BLOCK_MSG,
            size,
            bytes::Bytes::from(raw),
        ))
        .await
        .expect("send NewBlockMsg");
    })
}

fn session_peer<F>(pm: &Arc<ProtocolManager>, p: &Arc<Peer>, on_request: Option<F>)
where
    F: Fn(u64, usize) + Send + Sync + 'static,
{
    let pm_ans = Arc::clone(pm);
    let pid = p.id.clone();
    let on_req = on_request.map(Arc::new);
    let abs: AbsoluteHashFetcherFn = Arc::new(move |from, count| {
        if let Some(cb) = &on_req {
            cb(from, count);
        }
        let pm = Arc::clone(&pm_ans);
        let pid = pid.clone();
        let hashes = if from == 0 || count == 1 {
            vec![unknown_hash()]
        } else {
            Vec::new()
        };
        Box::pin(async move {
            let _ = pm.downloader.deliver_hashes(&pid, hashes, None).await;
            Ok(())
        })
    });
    let pm_blk = Arc::clone(pm);
    let pid_blk = p.id.clone();
    let blk: BlockFetcherFn = Arc::new(move |_| {
        let pm = Arc::clone(&pm_blk);
        let pid = pid_blk.clone();
        tokio::spawn(async move {
            let _ = pm.downloader.deliver_blocks(&pid, Vec::new(), None).await;
        });
        Box::pin(async { Ok(()) })
    });
    let rel: RelativeHashFetcherFn = Arc::new(|_| Box::pin(async { Ok(()) }));
    pm.downloader
        .register_peer(&p.id, PROTOCOL_VERSIONS[0] as i32, p.head(), rel, abs, blk)
        .unwrap();
}

fn session_start(from: u64, count: usize) -> bool {
    from == 0 && count == MAX_HASH_FETCH
}

fn test_chain(n: u64) -> Vec<Arc<DetailedMomentum>> {
    let mut chain = Vec::with_capacity(n as usize);
    let mut prev = Hash::ZERO;
    for height in 1..=n {
        let mut m = Momentum {
            height,
            previous_hash: prev,
            timestamp_unix: 1_700_000_000 + height,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        prev = m.hash;
        chain.push(Arc::new(DetailedMomentum::new(m, Vec::new())));
    }
    chain
}

fn serving_peer(pm: &Arc<ProtocolManager>, p: &Arc<Peer>, chain: Vec<Arc<DetailedMomentum>>) {
    let mut by_hash = HashMap::new();
    for d in &chain {
        by_hash.insert(d.momentum.hash, Arc::clone(d));
    }
    let by_hash = Arc::new(by_hash);
    let chain = Arc::new(chain);

    let pm_h = Arc::clone(pm);
    let pid_h = p.id.clone();
    let chain_h = Arc::clone(&chain);
    let abs: AbsoluteHashFetcherFn = Arc::new(move |from, count| {
        let reply: Vec<Hash> = if from == 0 || count == 1 {
            vec![unknown_hash()]
        } else if from >= 1 && from <= chain_h.len() as u64 {
            chain_h[(from - 1) as usize..]
                .iter()
                .map(|d| d.momentum.hash)
                .collect()
        } else {
            Vec::new()
        };
        let pm = Arc::clone(&pm_h);
        let pid = pid_h.clone();
        tokio::spawn(async move {
            let _ = pm.downloader.deliver_hashes(&pid, reply, None).await;
        });
        Box::pin(async { Ok(()) })
    });

    let pm_b = Arc::clone(pm);
    let pid_b = p.id.clone();
    let by_hash_b = Arc::clone(&by_hash);
    let blk: BlockFetcherFn = Arc::new(move |requested| {
        let blocks: Vec<Arc<DetailedMomentum>> = requested
            .iter()
            .filter_map(|h| by_hash_b.get(h).cloned())
            .collect();
        let pm = Arc::clone(&pm_b);
        let pid = pid_b.clone();
        tokio::spawn(async move {
            let _ = pm.downloader.deliver_blocks(&pid, blocks, None).await;
        });
        Box::pin(async { Ok(()) })
    });

    let rel: RelativeHashFetcherFn = Arc::new(|_| Box::pin(async { Ok(()) }));
    pm.downloader
        .register_peer(&p.id, PROTOCOL_VERSIONS[0] as i32, p.head(), rel, abs, blk)
        .unwrap();
}

/// `TestSyncerPassesOverUnproductiveBestPeer`.
#[tokio::test]
async fn syncer_passes_over_unproductive_best_peer() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(1, 10, &clock);
    let liar = add_peer(&pm, 1, 1_000_000);
    let honest = add_peer(&pm, 2, 12);

    let liar_sessions = Arc::new(AtomicI32::new(0));
    let ls = Arc::clone(&liar_sessions);
    session_peer(
        &pm,
        &liar,
        Some(move |from, count| {
            if session_start(from, count) {
                ls.fetch_add(1, Ordering::SeqCst);
            }
        }),
    );

    let honest_asked = Arc::new(AtomicBool::new(false));
    let honest_notify = Arc::new(Notify::new());
    let ha = Arc::clone(&honest_asked);
    let hn = Arc::clone(&honest_notify);
    session_peer(
        &pm,
        &honest,
        Some(move |_, _| {
            ha.store(true, Ordering::SeqCst);
            hn.notify_waiters();
        }),
    );

    pm.start();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let _ = pm.new_peer_tx.try_send(Arc::clone(&liar));
        if honest_asked.load(Ordering::SeqCst) {
            assert!(
                liar_sessions.load(Ordering::SeqCst) > 0,
                "honest peer asked before best peer had a session"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "syncer never asked honest peer; liar had {} sessions",
            liar_sessions.load(Ordering::SeqCst)
        );
        tokio::select! {
            _ = honest_notify.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }
    pm.stop().await;
}

struct GossipBridge {
    parent: Momentum,
    inserted: Notify,
    inserted_flag: AtomicBool,
    imports: AtomicI32,
}

impl GossipBridge {
    fn new(parent: Momentum) -> Arc<Self> {
        Arc::new(Self {
            parent,
            inserted: Notify::new(),
            inserted_flag: AtomicBool::new(false),
            imports: AtomicI32::new(0),
        })
    }
}

impl TxPool for GossipBridge {
    fn add_account_blocks(&self, _blocks: &[AccountBlock]) -> Result<(), Error> {
        Ok(())
    }
    fn get_transactions(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
}

impl ChainManager for GossipBridge {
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
    fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        self.imports.fetch_add(1, Ordering::SeqCst);
        self.inserted_flag.store(true, Ordering::SeqCst);
        self.inserted.notify_waiters();
        (0, None)
    }
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        (0, false, None)
    }
    fn verify_momentum(&self, _detailed: &DetailedMomentum) -> Result<(), Error> {
        Ok(())
    }
}

/// `TestGossipImportedWhileBestPeerIsAhead`.
#[tokio::test]
async fn gossip_imported_while_best_peer_is_ahead() {
    let clock = SteppedClock::new();
    let mut parent = Momentum {
        height: 10,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();
    let mut block = Momentum {
        height: 11,
        previous_hash: parent.hash,
        timestamp_unix: parent.timestamp_unix + 10,
        ..Default::default()
    };
    block.hash = block.compute_hash();

    let bridge = GossipBridge::new(parent);
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    add_peer(&pm, 9, 1_000_000);
    assert_eq!(
        pm.sync_info().state,
        crate::interfaces::SyncState::Syncing,
        "expected Syncing while best peer is ahead"
    );
    pm.fetcher.start();

    let (app, net) = msg_pipe();
    let relay = Arc::new(Peer::new(1, 1, StubP2pPeer::new(1), net));
    relay.set_td(10);
    pm.peers.register(Arc::clone(&relay)).unwrap();

    let send_t = send_new_block(Arc::clone(&app), DetailedMomentum::new(block, Vec::new()));
    pm.handle_msg(&relay).await.unwrap();
    send_t.await.unwrap();

    timeout(Duration::from_secs(5), async {
        while !bridge.inserted_flag.load(Ordering::SeqCst) {
            bridge.inserted.notified().await;
        }
    })
    .await
    .expect("gossiped child momentum was not imported while syncing");

    assert_eq!(
        pm.sync_info().state,
        crate::interfaces::SyncState::Syncing,
        "expected Syncing after child import"
    );
    assert!(
        !pm.try_recv_sync_req(),
        "a child of the local head asked for no session"
    );

    app.close();
    pm.fetcher.stop().await;
    pm.stop().await;
}

/// `TestUnproductiveSessionBacksPeerOff`.
#[tokio::test]
async fn unproductive_session_backs_off_and_expires() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(1, 10, &clock);
    let liar = add_peer(&pm, 1, 1_000_000);
    let honest = add_peer(&pm, 2, 12);
    assert!(
        Arc::ptr_eq(&pm.sync_peer().unwrap(), &liar),
        "expected liar to be selected before unproductive session"
    );

    let asked = Arc::new(AtomicI32::new(0));
    let asked_c = Arc::clone(&asked);
    session_peer(
        &pm,
        &liar,
        Some(move |from, count| {
            if session_start(from, count) {
                asked_c.fetch_add(1, Ordering::SeqCst);
            }
        }),
    );

    pm.synchronise(Some(Arc::clone(&liar))).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(pm.unproductive.active(&liar.id));
    assert!(pm.peers.peer(&liar.id).is_some());
    assert!(Arc::ptr_eq(&pm.sync_peer().unwrap(), &honest));

    // Asked directly while backed off -> no session.
    pm.synchronise(Some(Arc::clone(&liar))).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    clock.advance(UNPRODUCTIVE_PEER_BACKOFF);
    assert!(!pm.unproductive.active(&liar.id));
    // Until a session imports, peer that waited longest goes first.
    assert!(Arc::ptr_eq(&pm.sync_peer().unwrap(), &honest));
    pm.stop().await;
}

/// `TestSyncPeerNilWhenAllPassedOver`.
#[tokio::test]
async fn sync_peer_nil_when_all_passed_over() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(1, 10, &clock);
    let p = add_peer(&pm, 1, 1_000_000);
    pm.unproductive.add(&p.id);
    assert!(pm.sync_peer().is_none());
    pm.stop().await;
}

/// `TestProductiveSessionKeepsPeer`.
#[tokio::test]
async fn productive_session_keeps_peer() {
    let clock = SteppedClock::new();
    let (pm, bridge) = new_readiness_manager(1, 10, &clock);
    let p = add_peer(&pm, 1, 1_000_000);
    bridge.moved.store(true, Ordering::SeqCst);
    let once = Arc::new(AtomicBool::new(false));
    let pm_c = Arc::clone(&pm);
    session_peer(
        &pm,
        &p,
        Some(move |_, _| {
            if !once.swap(true, Ordering::SeqCst) {
                assert!(pm_c.insert_from_download(&[]).1.is_none());
            }
        }),
    );
    pm.synchronise(Some(Arc::clone(&p))).await;
    assert!(!pm.unproductive.active(&p.id));
    pm.stop().await;
}

/// `TestSessionOvertakenByGossipKeepsPeer`.
#[tokio::test]
async fn session_overtaken_by_gossip_keeps_peer() {
    let clock = SteppedClock::new();
    let (pm, bridge) = new_readiness_manager(1, 10, &clock);
    let p = add_peer(&pm, 1, 15);
    let b_c = Arc::clone(&bridge);
    session_peer(
        &pm,
        &p,
        Some(move |_, _| {
            b_c.height.store(15, Ordering::SeqCst);
        }),
    );
    pm.synchronise(Some(Arc::clone(&p))).await;
    assert!(!pm.unproductive.active(&p.id));
    assert!(!pm.prefer_waiting.load(Ordering::SeqCst));
    pm.stop().await;
}

/// `TestSessionOneAheadNotJudged`.
#[tokio::test]
async fn session_one_ahead_not_judged() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(1, 10, &clock);
    let p = add_peer(&pm, 1, 11);
    session_peer::<fn(u64, usize)>(&pm, &p, None);
    pm.synchronise(Some(Arc::clone(&p))).await;
    assert!(!pm.unproductive.active(&p.id));
    assert!(!pm.prefer_waiting.load(Ordering::SeqCst));
    pm.stop().await;
}

/// `TestSessionWithOtherPeerAtFaultKeepsOrigin`.
#[tokio::test]
async fn session_with_other_peer_at_fault_keeps_origin() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(1, 10, &clock);
    let origin = add_peer(&pm, 1, 1_000_000);
    let supplier = add_peer(&pm, 2, 1_000_000);
    let once = Arc::new(AtomicBool::new(false));
    let pm_c = Arc::clone(&pm);
    let sup_id = supplier.id.clone();
    session_peer(
        &pm,
        &origin,
        Some(move |_, _| {
            if !once.swap(true, Ordering::SeqCst) {
                pm_c.drop_from_download(&sup_id);
            }
        }),
    );
    pm.synchronise(Some(Arc::clone(&origin))).await;
    assert!(!pm.unproductive.active(&origin.id));
    assert!(pm.prefer_waiting.load(Ordering::SeqCst));
    assert!(pm.peers.peer(&supplier.id).is_none());
    pm.stop().await;
}

/// `TestBusyDownloaderKeepsPeer`.
#[tokio::test]
async fn busy_downloader_keeps_peer() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(1, 10, &clock);
    let running = add_peer(&pm, 1, 12);
    let waiting = add_peer(&pm, 2, 1_000_000);

    let entered = Arc::new(Notify::new());
    let entered_flag = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let release_flag = Arc::new(AtomicBool::new(false));

    let pm_r = Arc::clone(&pm);
    let pid_r = running.id.clone();
    let ent = Arc::clone(&entered);
    let ent_f = Arc::clone(&entered_flag);
    let rel_n = Arc::clone(&release);
    let rel_f = Arc::clone(&release_flag);
    let abs: AbsoluteHashFetcherFn = Arc::new(move |from, count| {
        let pm = Arc::clone(&pm_r);
        let pid = pid_r.clone();
        let ent = Arc::clone(&ent);
        let ent_f = Arc::clone(&ent_f);
        let rel_n = Arc::clone(&rel_n);
        let rel_f = Arc::clone(&rel_f);
        Box::pin(async move {
            if !ent_f.swap(true, Ordering::SeqCst) {
                ent.notify_waiters();
                while !rel_f.load(Ordering::SeqCst) {
                    rel_n.notified().await;
                }
            }
            let hashes = if from == 0 || count == 1 {
                vec![unknown_hash()]
            } else {
                Vec::new()
            };
            let _ = pm.downloader.deliver_hashes(&pid, hashes, None).await;
            Ok(())
        })
    });
    pm.downloader
        .register_peer(
            &running.id,
            PROTOCOL_VERSIONS[0] as i32,
            running.head(),
            Arc::new(|_| Box::pin(async { Ok(()) })),
            abs,
            Arc::new(|_| Box::pin(async { Ok(()) })),
        )
        .unwrap();
    session_peer::<fn(u64, usize)>(&pm, &waiting, None);

    let pm_t = Arc::clone(&pm);
    let run_t = Arc::clone(&running);
    let sync_task = tokio::spawn(async move {
        pm_t.downloader
            .synchronise(&run_t.id, run_t.head(), run_t.td())
            .await;
    });

    timeout(Duration::from_secs(5), async {
        while !entered_flag.load(Ordering::SeqCst) {
            entered.notified().await;
        }
    })
    .await
    .expect("session did not start");

    pm.synchronise(Some(Arc::clone(&waiting))).await;
    assert!(!pm.unproductive.active(&waiting.id));

    release_flag.store(true, Ordering::SeqCst);
    release.notify_waiters();
    sync_task.await.unwrap();
    pm.stop().await;
}

struct GrowingBridge {
    height: AtomicU64,
}

impl TxPool for GrowingBridge {
    fn add_account_blocks(&self, _blocks: &[AccountBlock]) -> Result<(), Error> {
        Ok(())
    }
    fn get_transactions(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
}

impl ChainManager for GrowingBridge {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn get_block(&self, _hash: Hash) -> Option<Arc<DetailedMomentum>> {
        None
    }
    fn get_block_by_number(&self, _num: u64) -> Result<Option<Momentum>, Error> {
        Ok(None)
    }
    fn current_block(&self) -> Momentum {
        Momentum {
            height: self.height.load(Ordering::SeqCst),
            ..Default::default()
        }
    }
    fn status(&self) -> (u64, Hash, Hash) {
        (0, Hash::ZERO, Hash::ZERO)
    }
    fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        (0, None)
    }
    fn insert_chain_moved(
        &self,
        momentums: &[Arc<DetailedMomentum>],
    ) -> (usize, bool, Option<Error>) {
        let Some(last) = momentums.last().map(|d| d.momentum.height) else {
            return (0, false, None);
        };
        loop {
            let h = self.height.load(Ordering::SeqCst);
            if last <= h {
                return (0, false, None);
            }
            if self
                .height
                .compare_exchange(h, last, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return (0, true, None);
            }
        }
    }
    fn verify_momentum(&self, _detailed: &DetailedMomentum) -> Result<(), Error> {
        Ok(())
    }
}

/// `TestSyncerRecoversGapUnderIdentityChurn`.
#[tokio::test]
async fn syncer_recovers_gap_under_identity_churn() {
    let bridge = Arc::new(GrowingBridge {
        height: AtomicU64::new(10),
    });
    let pm = ProtocolManager::new(1, 1, Arc::clone(&bridge) as Arc<dyn ChainBridge>);
    let honest = add_peer(&pm, 1, 12);
    serving_peer(&pm, &honest, test_chain(12));

    pm.start();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut id: u8 = 2;
    loop {
        assert!(id >= 2, "ran out of identities");
        let liar = add_peer(&pm, id, 1_000_000);
        session_peer::<fn(u64, usize)>(&pm, &liar, None);
        let liar2 = add_peer(&pm, id + 1, 1_000_000);
        session_peer::<fn(u64, usize)>(&pm, &liar2, None);
        let _ = pm.new_peer_tx.try_send(liar);
        if bridge.height.load(Ordering::SeqCst) >= 12 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "node stayed at height {} after {id} identities",
            bridge.height.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        id = id.wrapping_add(2);
    }
    pm.stop().await;
}

struct BlockingInsertBridge {
    height: u64,
    entered: Notify,
    entered_flag: AtomicBool,
    release_tx: parking_lot::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    release_rx: parking_lot::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    err: Option<Error>,
}

impl BlockingInsertBridge {
    fn new(height: u64, err: Option<Error>) -> Arc<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        Arc::new(Self {
            height,
            entered: Notify::new(),
            entered_flag: AtomicBool::new(false),
            release_tx: parking_lot::Mutex::new(Some(tx)),
            release_rx: parking_lot::Mutex::new(Some(rx)),
            err,
        })
    }

    fn release(&self) {
        if let Some(tx) = self.release_tx.lock().take() {
            let _ = tx.send(());
        }
    }
}

impl TxPool for BlockingInsertBridge {
    fn add_account_blocks(&self, _blocks: &[AccountBlock]) -> Result<(), Error> {
        Ok(())
    }
    fn get_transactions(&self) -> Vec<AccountBlock> {
        Vec::new()
    }
}

impl ChainManager for BlockingInsertBridge {
    fn has_block(&self, _hash: Hash) -> bool {
        false
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
        Ok(Vec::new())
    }
    fn get_block(&self, _hash: Hash) -> Option<Arc<DetailedMomentum>> {
        None
    }
    fn get_block_by_number(&self, _num: u64) -> Result<Option<Momentum>, Error> {
        Ok(None)
    }
    fn current_block(&self) -> Momentum {
        Momentum {
            height: self.height,
            ..Default::default()
        }
    }
    fn status(&self) -> (u64, Hash, Hash) {
        (0, Hash::ZERO, Hash::ZERO)
    }
    fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        (0, None)
    }
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        self.entered_flag.store(true, Ordering::SeqCst);
        self.entered.notify_waiters();
        let rx = self.release_rx.lock().take();
        if let Some(rx) = rx {
            let _ = rx.recv();
        }
        (0, false, self.err.clone())
    }
    fn verify_momentum(&self, _detailed: &DetailedMomentum) -> Result<(), Error> {
        Ok(())
    }
}

/// `TestJudgementWaitsForPendingImports`.
#[tokio::test]
async fn judgement_waits_for_pending_imports() {
    let clock = SteppedClock::new();
    let bridge = BlockingInsertBridge::new(10, None);
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    let p = add_peer(&pm, 1, 1_000_000);
    serving_peer(&pm, &p, test_chain(3));

    let pm_s = Arc::clone(&pm);
    let p_s = Arc::clone(&p);
    let sync_task = tokio::spawn(async move {
        pm_s.synchronise(Some(p_s)).await;
    });

    timeout(Duration::from_secs(10), async {
        while !bridge.entered_flag.load(Ordering::SeqCst) {
            bridge.entered.notified().await;
        }
    })
    .await
    .expect("session did not reach import");

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !sync_task.is_finished(),
        "session returned while worker held blocks"
    );
    assert!(!pm.unproductive.active(&p.id));

    bridge.release();
    timeout(Duration::from_secs(10), sync_task)
        .await
        .expect("session did not finish after import")
        .unwrap();
    assert!(pm.unproductive.active(&p.id));
    pm.stop().await;
}

/// `TestWaitingPeerServedBeforeReturningPeers`.
#[tokio::test]
async fn waiting_peer_served_before_returning_peers() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(1, 10, &clock);
    for id in 1..=3u8 {
        let p = add_peer(&pm, id, 1_000_000);
        session_peer::<fn(u64, usize)>(&pm, &p, None);
    }
    let honest = add_peer(&pm, 4, 12);
    let honest_sessions = Arc::new(AtomicI32::new(0));
    let hs = Arc::clone(&honest_sessions);
    session_peer(
        &pm,
        &honest,
        Some(move |from, count| {
            if session_start(from, count) {
                hs.fetch_add(1, Ordering::SeqCst);
            }
        }),
    );

    for _ in 0..5 {
        if honest_sessions.load(Ordering::SeqCst) > 0 {
            break;
        }
        pm.synchronise(pm.sync_peer()).await;
        clock.advance(UNPRODUCTIVE_PEER_BACKOFF);
    }
    assert!(honest_sessions.load(Ordering::SeqCst) > 0);
    pm.stop().await;
}

/// `TestGapGossipRequestsSync`.
#[tokio::test]
async fn gap_gossip_requests_sync() {
    let clock = SteppedClock::new();
    let mut parent = Momentum {
        height: 10,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();
    let bridge = GossipBridge::new(parent.clone());
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    pm.fetcher.start();

    let (app, net) = msg_pipe();
    let gossiper = Arc::new(Peer::new(1, 1, StubP2pPeer::new(1), net));
    gossiper.set_td(10);
    pm.peers.register(Arc::clone(&gossiper)).unwrap();
    let asked = Arc::new(AtomicI32::new(0));
    let asked_c = Arc::clone(&asked);
    session_peer(
        &pm,
        &gossiper,
        Some(move |_, _| {
            asked_c.fetch_add(1, Ordering::SeqCst);
        }),
    );

    let mut block = Momentum {
        height: 13,
        previous_hash: Hash::new(b"other"),
        timestamp_unix: parent.timestamp_unix + 30,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    let send_t = send_new_block(Arc::clone(&app), DetailedMomentum::new(block, Vec::new()));
    pm.handle_msg(&gossiper).await.unwrap();
    send_t.await.unwrap();

    assert_eq!(gossiper.td(), 13);
    assert!(
        pm.try_recv_sync_req(),
        "gap did not ask syncer for a session"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        asked.load(Ordering::SeqCst),
        0,
        "handler started session itself"
    );

    app.close();
    pm.fetcher.stop().await;
    pm.stop().await;
}

/// `TestSynchroniseRespectsMinPeers`.
#[tokio::test]
async fn synchronise_respects_min_peers() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(2, 10, &clock);
    let p = add_peer(&pm, 1, 1_000_000);
    let asked = Arc::new(AtomicI32::new(0));
    let asked_c = Arc::clone(&asked);
    session_peer(
        &pm,
        &p,
        Some(move |_, _| {
            asked_c.fetch_add(1, Ordering::SeqCst);
        }),
    );
    pm.synchronise(Some(p)).await;
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    pm.stop().await;
}

/// `TestForkAtNextHeightRequestsSync`.
#[tokio::test]
async fn fork_at_next_height_requests_sync() {
    let clock = SteppedClock::new();
    let mut parent = Momentum {
        height: 10,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();
    let bridge = GossipBridge::new(parent.clone());
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    pm.fetcher.start();

    let (app, net) = msg_pipe();
    let relay = Arc::new(Peer::new(1, 1, StubP2pPeer::new(1), net));
    relay.set_td(10);
    pm.peers.register(Arc::clone(&relay)).unwrap();

    let mut alt_prev = [0u8; 32];
    alt_prev[0] = 7;
    let mut block = Momentum {
        height: 11,
        previous_hash: Hash::from_bytes(&alt_prev).unwrap(),
        timestamp_unix: parent.timestamp_unix + 10,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    let send_t = send_new_block(Arc::clone(&app), DetailedMomentum::new(block, Vec::new()));
    pm.handle_msg(&relay).await.unwrap();
    send_t.await.unwrap();

    assert_eq!(relay.td(), 11);
    assert!(pm.try_recv_sync_req());
    app.close();
    pm.fetcher.stop().await;
    pm.stop().await;
}

/// `TestUnproductiveSessionBlame`.
#[tokio::test]
async fn unproductive_session_blame() {
    let stall = Error::msg("block download stalled");
    let cases: [(&str, Option<Error>, bool, bool, bool); 5] = [
        ("hash list ran out", None, false, false, true),
        ("origin removed", Some(stall.clone()), true, false, true),
        (
            "ended without blame",
            Some(stall.clone()),
            false,
            false,
            false,
        ),
        (
            "other peer removed",
            Some(stall.clone()),
            false,
            true,
            false,
        ),
        ("origin and other removed", Some(stall), true, true, false),
    ];
    for (name, ended, drop_origin, drop_other, want_passed) in cases {
        let clock = SteppedClock::new();
        let (pm, _) = new_readiness_manager(1, 10, &clock);
        let origin = add_peer(&pm, 1, 1_000_000);
        let other = add_peer(&pm, 2, 12);
        pm.session.begin(&origin.id);
        if drop_origin {
            pm.drop_from_download(&origin.id);
        }
        if drop_other {
            pm.drop_from_download(&other.id);
        }
        pm.judge_session(
            &origin.id,
            1_000_000,
            pm.progress.import_count(),
            ended.as_ref(),
        );
        pm.session.end();
        assert_eq!(pm.unproductive.active(&origin.id), want_passed, "{name}");
        assert!(pm.prefer_waiting.load(Ordering::SeqCst), "{name}");
        pm.stop().await;
    }
}

/// `TestEqualHeightTieGoesToWaitingPeer`.
#[tokio::test]
async fn equal_height_tie_goes_to_waiting_peer() {
    let clock = SteppedClock::new();
    let (pm, _) = new_readiness_manager(1, 10, &clock);
    let first = add_peer(&pm, 1, 11);
    let second = add_peer(&pm, 2, 11);
    assert!(Arc::ptr_eq(&pm.sync_peer().unwrap(), &first));
    pm.peers.mark_turn(&first);
    assert!(Arc::ptr_eq(&pm.sync_peer().unwrap(), &second));
    pm.stop().await;
}

/// `TestChildAdmittedOncePerPeerWhileSyncing`.
#[tokio::test]
async fn child_admitted_once_per_peer_while_syncing() {
    let clock = SteppedClock::new();
    let mut parent = Momentum {
        height: 10,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();
    let bridge = GossipBridge::new(parent.clone());
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    add_peer(&pm, 9, 1_000_000);
    pm.fetcher.start();

    let gossip = |from: &Arc<Peer>, app: &Arc<zenon_p2p::MsgPipeRw>, stamp: u64| {
        let mut block = Momentum {
            height: 11,
            previous_hash: parent.hash,
            timestamp_unix: stamp,
            ..Default::default()
        };
        block.hash = block.compute_hash();
        let send_t = send_new_block(Arc::clone(app), DetailedMomentum::new(block, Vec::new()));
        let pm = Arc::clone(&pm);
        let from = Arc::clone(from);
        async move {
            pm.handle_msg(&from).await.unwrap();
            send_t.await.unwrap();
        }
    };

    let wait_imports = |want: i32| {
        let bridge = Arc::clone(&bridge);
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while bridge.imports.load(Ordering::SeqCst) < want
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(bridge.imports.load(Ordering::SeqCst), want);
        }
    };

    let (app_a, net_a) = msg_pipe();
    let a = Arc::new(Peer::new(1, 1, StubP2pPeer::new(1), net_a));
    a.set_td(10);
    pm.peers.register(Arc::clone(&a)).unwrap();

    gossip(&a, &app_a, 1_700_000_010).await;
    wait_imports(1).await;
    gossip(&a, &app_a, 1_700_000_011).await;
    wait_imports(1).await;

    let (app_b, net_b) = msg_pipe();
    let b = Arc::new(Peer::new(1, 1, StubP2pPeer::new(2), net_b));
    b.set_td(10);
    pm.peers.register(Arc::clone(&b)).unwrap();

    gossip(&b, &app_b, 1_700_000_012).await;
    wait_imports(2).await;

    app_a.close();
    app_b.close();
    pm.fetcher.stop().await;
    pm.stop().await;
}

/// `TestImportFailureAfterCompleteSessionKeepsOrigin`.
#[tokio::test]
async fn import_failure_after_complete_session_keeps_origin() {
    let clock = SteppedClock::new();
    let bridge = BlockingInsertBridge::new(
        10,
        Some(Error::wrap(
            Error::sentinel(&ERR_BATCH_INCONCLUSIVE),
            "refused",
        )),
    );
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    let p = add_peer(&pm, 1, 1_000_000);
    serving_peer(&pm, &p, test_chain(3));

    let pm_s = Arc::clone(&pm);
    let p_s = Arc::clone(&p);
    let sync_task = tokio::spawn(async move {
        pm_s.synchronise(Some(p_s)).await;
    });

    timeout(Duration::from_secs(10), async {
        while !bridge.entered_flag.load(Ordering::SeqCst) {
            bridge.entered.notified().await;
        }
    })
    .await
    .expect("session did not reach import");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while pm.downloader.synchronising() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "retrieval did not complete"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    bridge.release();
    timeout(Duration::from_secs(10), sync_task)
        .await
        .expect("session not judged after import")
        .unwrap();

    assert!(!pm.unproductive.active(&p.id));
    assert!(pm.prefer_waiting.load(Ordering::SeqCst));
    assert!(pm.peers.peer(&p.id).is_some());
    pm.stop().await;
}

/// `TestChildAdmissionByNodeAndParent`.
#[tokio::test]
async fn child_admission_by_node_and_parent() {
    let clock = SteppedClock::new();
    let mut parent = Momentum {
        height: 10,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();
    let bridge = GossipBridge::new(parent.clone());
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    add_peer(&pm, 9, 1_000_000);
    pm.fetcher.start();

    let (app1, net1) = msg_pipe();
    let relay = Arc::new(Peer::new(1, 1, StubP2pPeer::new(1), net1));
    relay.set_td(12);
    pm.peers.register(Arc::clone(&relay)).unwrap();

    let mut b1 = Momentum {
        height: 11,
        previous_hash: parent.hash,
        timestamp_unix: 1_700_000_010,
        ..Default::default()
    };
    b1.hash = b1.compute_hash();
    let t1 = send_new_block(Arc::clone(&app1), DetailedMomentum::new(b1, Vec::new()));
    pm.handle_msg(&relay).await.unwrap();
    t1.await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while bridge.imports.load(Ordering::SeqCst) < 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(bridge.imports.load(Ordering::SeqCst), 1);

    // Same node on a new connection.
    pm.peers.unregister(&relay.id).unwrap();
    let (app2, net2) = msg_pipe();
    let again = Arc::new(Peer::new(1, 1, StubP2pPeer::new(1), net2));
    again.set_td(10);
    pm.peers.register(Arc::clone(&again)).unwrap();

    let mut b2 = Momentum {
        height: 11,
        previous_hash: parent.hash,
        timestamp_unix: 1_700_000_011,
        ..Default::default()
    };
    b2.hash = b2.compute_hash();
    let t2 = send_new_block(Arc::clone(&app2), DetailedMomentum::new(b2, Vec::new()));
    pm.handle_msg(&again).await.unwrap();
    t2.await.unwrap();

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(bridge.imports.load(Ordering::SeqCst), 1);

    app1.close();
    app2.close();
    pm.fetcher.stop().await;
    pm.stop().await;
}

/// `TestGapFromPeerAlreadyAheadRequestsSync`.
#[tokio::test]
async fn gap_from_peer_already_ahead_requests_sync() {
    let clock = SteppedClock::new();
    let mut parent = Momentum {
        height: 10,
        timestamp_unix: 1_700_000_000,
        ..Default::default()
    };
    parent.hash = parent.compute_hash();
    let bridge = GossipBridge::new(parent.clone());
    let pm = ProtocolManager::new_with_clock(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        clock.now_fn(),
    );
    pm.fetcher.start();

    let (app, net) = msg_pipe();
    let relay = Arc::new(Peer::new(1, 1, StubP2pPeer::new(1), net));
    relay.set_td(15);
    pm.peers.register(Arc::clone(&relay)).unwrap();

    let mut prev1 = [0u8; 32];
    prev1[0] = 1;
    let mut block = Momentum {
        height: 13,
        previous_hash: Hash::from_bytes(&prev1).unwrap(),
        timestamp_unix: parent.timestamp_unix + 30,
        ..Default::default()
    };
    block.hash = block.compute_hash();
    let send_t = send_new_block(Arc::clone(&app), DetailedMomentum::new(block, Vec::new()));
    pm.handle_msg(&relay).await.unwrap();
    send_t.await.unwrap();

    assert_eq!(relay.td(), 15);
    assert!(pm.try_recv_sync_req());
    app.close();
    pm.fetcher.stop().await;
    pm.stop().await;
}

/// `TestMarkTurnStampsServedConnectionOnly`.
#[test]
fn mark_turn_stamps_served_connection_only() {
    let ps = PeerSet::new();
    let served = new_stub_peer(1);
    ps.register(Arc::clone(&served)).unwrap();
    ps.unregister(&served.id).unwrap();
    let again = new_stub_peer(1);
    ps.register(Arc::clone(&again)).unwrap();
    let other = new_stub_peer(2);
    ps.register(other).unwrap();

    ps.mark_turn(&served);
    let got = ps.least_recently_served_where(|_| true).unwrap();
    assert!(Arc::ptr_eq(&got, &again));
}

/// `TestChildAdmissionStaleHeadAndCap`.
#[test]
fn child_admission_stale_head_and_cap() {
    let c = ChildAdmission::new();
    let mk = |b: u8| {
        let mut raw = [0u8; 32];
        raw[0] = b;
        Hash::from_bytes(&raw).unwrap()
    };
    let (h10, h11, j11, h12) = (mk(10), mk(11), mk(0x11), mk(12));

    let cur = std::cell::RefCell::new(Momentum {
        height: 11,
        hash: h11,
        ..Default::default()
    });
    let head = || cur.borrow().clone();

    assert!(c.admit("a", h11, head));
    assert!(!c.admit("b", h10, head));

    // Head replaced at same height.
    *cur.borrow_mut() = Momentum {
        height: 11,
        hash: j11,
        ..Default::default()
    };
    assert!(c.admit("a", j11, head));
    assert!(!c.admit("b", h11, head));
    assert!(!c.admit("a", j11, head));

    for i in 0..CHILD_ADMISSION_CAP {
        c.admit(&format!("n{i}"), j11, head);
    }
    assert!(!c.admit("late", j11, head));

    *cur.borrow_mut() = Momentum {
        height: 12,
        hash: h12,
        ..Default::default()
    };
    assert!(c.admit("late", h12, head));
}
