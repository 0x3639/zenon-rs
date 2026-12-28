//! Port of all 8 tests in `protocol/handler_broadcast_test.go` (issue #262).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::{mpsc, Notify};
use tokio::time::{timeout, Duration};
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::{lock_rank, Mutex};
use zenon_common::types::Hash;
use zenon_nom::{
    encode_account_blocks, encode_detailed_momentum, AccountBlock, DetailedMomentum, Momentum,
};
use zenon_p2p::{
    msg_pipe, send_raw, BoxFuture, DiscReason, Msg, MsgReadWriter, MsgReader, MsgWriter, P2pError,
};

use crate::error::Error;
use crate::handler::ProtocolManager;
use crate::interfaces::{ChainBridge, ChainManager, GossipAdmission, InsertChainResult, TxPool};
use crate::peer::{ensure_momentum_wire_cache, Peer};
use crate::peer_broadcast::{BroadcastQueue, MAX_QUEUED_BROADCAST_BYTES};
use crate::protocol::{
    encode_hash_list, StatusData, NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, PROTOCOL_VERSIONS,
    STATUS_MSG, TX_MSG,
};
use crate::tests::{StubChainBridge, StubP2pPeer};

pub(crate) const BROADCAST_TEST_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SentMsg {
    pub(crate) code: u64,
    pub(crate) payload: Vec<u8>,
}

pub(crate) struct RecordingRw {
    tx: mpsc::UnboundedSender<SentMsg>,
}

impl RecordingRw {
    pub(crate) fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<SentMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Arc::new(Self { tx }), rx)
    }
}

impl MsgReader for RecordingRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async { Ok(Msg::empty(0)) })
    }
}

impl MsgWriter for RecordingRw {
    fn write_msg(&self, mut msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        let b = msg.payload.read_all();
        let _ = self.tx.send(SentMsg {
            code: msg.code,
            payload: b,
        });
        Box::pin(async { Ok(()) })
    }
}

impl MsgReadWriter for RecordingRw {}

pub(crate) struct StallingRw {
    entered_tx: mpsc::UnboundedSender<()>,
    release: Notify,
    closed: Notify,
    released: AtomicBool,
    is_closed: AtomicBool,
    got_tx: mpsc::UnboundedSender<SentMsg>,
}

impl StallingRw {
    pub(crate) fn new() -> (
        Arc<Self>,
        mpsc::UnboundedReceiver<()>,
        mpsc::UnboundedReceiver<SentMsg>,
    ) {
        let (entered_tx, entered_rx) = mpsc::unbounded_channel();
        let (got_tx, got_rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                entered_tx,
                release: Notify::new(),
                closed: Notify::new(),
                released: AtomicBool::new(false),
                is_closed: AtomicBool::new(false),
                got_tx,
            }),
            entered_rx,
            got_rx,
        )
    }

    pub(crate) fn unblock(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.release.notify_waiters();
    }

    pub(crate) fn close(&self) {
        self.is_closed.store(true, Ordering::SeqCst);
        self.closed.notify_waiters();
    }
}

impl MsgReader for StallingRw {
    fn read_msg(&self) -> BoxFuture<'_, Result<Msg, P2pError>> {
        Box::pin(async { Ok(Msg::empty(0)) })
    }
}

impl MsgWriter for StallingRw {
    fn write_msg(&self, mut msg: Msg) -> BoxFuture<'_, Result<(), P2pError>> {
        let code = msg.code;
        let payload = msg.payload.read_all();
        let _ = self.entered_tx.send(());
        Box::pin(async move {
            loop {
                if self.released.load(Ordering::SeqCst) {
                    let _ = self.got_tx.send(SentMsg { code, payload });
                    return Ok(());
                }
                if self.is_closed.load(Ordering::SeqCst) {
                    return Err(P2pError::other("stalled stream closed"));
                }
                tokio::select! {
                    _ = self.release.notified() => {}
                    _ = self.closed.notified() => {}
                }
            }
        })
    }
}

impl MsgReadWriter for StallingRw {}

struct HasBlockBridge;

impl TxPool for HasBlockBridge {
    fn add_account_blocks(
        &self,
        _blocks: &[AccountBlock],
        _cancel: &CancellationToken,
    ) -> GossipAdmission {
        GossipAdmission::default()
    }
}

impl ChainManager for HasBlockBridge {
    fn has_block(&self, _hash: Hash) -> bool {
        true
    }
    fn get_block_hashes_from_hash(&self, _hash: Hash, _amount: u64) -> Result<Vec<Hash>, Error> {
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
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        (0, false, None)
    }
}

fn new_broadcast_test_manager() -> Arc<ProtocolManager> {
    ProtocolManager::new(1, 1, Arc::new(HasBlockBridge) as Arc<dyn ChainBridge>)
}

fn test_momentum(n: u8) -> Arc<DetailedMomentum> {
    let mut m = Momentum {
        height: u64::from(n) + 2,
        timestamp_unix: 1_700_000_000 + u64::from(n),
        ..Default::default()
    };
    m.hash = m.compute_hash();
    ensure_momentum_wire_cache(&mut m);
    Arc::new(DetailedMomentum::new(m, Vec::new()))
}

fn test_account_block(n: u8) -> AccountBlock {
    let mut ab = AccountBlock {
        height: u64::from(n) + 1,
        ..Default::default()
    };
    ab.hash = ab.compute_hash();
    ab
}

fn encode_hashes(hashes: &[Hash]) -> Vec<u8> {
    encode_hash_list(hashes)
}

pub(crate) fn add_broadcast_peer_with_queue(
    pm: &ProtocolManager,
    np: Arc<StubP2pPeer>,
    rw: Arc<dyn MsgReadWriter>,
    queue: Option<Arc<BroadcastQueue>>,
) -> Arc<Peer> {
    let p = Arc::new(Peer::with_broadcast_queue(
        u64::from(PROTOCOL_VERSIONS[0]),
        1,
        np,
        rw,
        queue,
    ));
    p.start_broadcast();
    pm.peers.register(Arc::clone(&p)).expect("register");
    p
}

pub(crate) fn add_broadcast_peer(
    pm: &ProtocolManager,
    n: u8,
    rw: Arc<dyn MsgReadWriter>,
    on_disc: Option<Box<dyn FnOnce() + Send>>,
    queue_size: usize,
) -> (Arc<Peer>, mpsc::UnboundedReceiver<DiscReason>) {
    let (np, discs) = StubP2pPeer::with_disconnect(n, on_disc);
    let q = if queue_size > 0 {
        Some(Arc::new(BroadcastQueue::new(
            queue_size,
            MAX_QUEUED_BROADCAST_BYTES,
        )))
    } else {
        Some(Arc::new(BroadcastQueue::new(
            crate::peer_broadcast::MAX_QUEUED_BROADCASTS,
            MAX_QUEUED_BROADCAST_BYTES,
        )))
    };
    let p = add_broadcast_peer_with_queue(pm, np, rw, q);
    (p, discs)
}

async fn expect_msgs(who: &str, rx: &mut mpsc::UnboundedReceiver<SentMsg>, want: &[SentMsg]) {
    for (i, w) in want.iter().enumerate() {
        let got = timeout(BROADCAST_TEST_WAIT, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("{who}: message {i} (code {}) not received", w.code))
            .unwrap_or_else(|| panic!("{who}: channel closed before message {i}"));
        assert_eq!(&got, w, "{who}: message {i} mismatch");
    }
}

async fn expect_no_msg(who: &str, rx: &mut mpsc::UnboundedReceiver<SentMsg>) {
    if let Ok(Some(g)) = timeout(Duration::from_millis(50), rx.recv()).await {
        panic!("{who}: unexpected message code {}", g.code);
    }
}

/// `TestBroadcastDoesNotWaitOnStalledPeer`.
#[tokio::test]
async fn broadcast_does_not_wait_on_stalled_peer() {
    let pm = new_broadcast_test_manager();
    let (stalled, mut stalled_entered, mut stalled_got) = StallingRw::new();
    let stalled_c = Arc::clone(&stalled);
    let (sp, _s_discs) = add_broadcast_peer(
        &pm,
        1,
        Arc::clone(&stalled) as Arc<dyn MsgReadWriter>,
        Some(Box::new(move || stalled_c.close())),
        0,
    );

    let (h0, mut h0_got) = RecordingRw::new();
    let (h1, mut h1_got) = RecordingRw::new();
    let (hp0, _) = add_broadcast_peer(&pm, 10, h0, None, 0);
    let (hp1, _) = add_broadcast_peer(&pm, 11, h1, None, 0);

    let (m1, m2) = (test_momentum(1), test_momentum(2));
    let txs = [
        test_account_block(1),
        test_account_block(2),
        test_account_block(3),
    ];

    pm.broadcast_momentum(Arc::clone(&m1), true);
    timeout(BROADCAST_TEST_WAIT, stalled_entered.recv())
        .await
        .expect("writer did not start");
    for tx in &txs {
        pm.broadcast_account_block(tx);
    }
    pm.broadcast_momentum(Arc::clone(&m2), false);

    let mut want = vec![SentMsg {
        code: NEW_BLOCK_MSG,
        payload: encode_detailed_momentum(&m1).unwrap(),
    }];
    for tx in &txs {
        want.push(SentMsg {
            code: TX_MSG,
            payload: encode_account_blocks(std::slice::from_ref(tx)).unwrap(),
        });
    }
    want.push(SentMsg {
        code: NEW_BLOCK_HASHES_MSG,
        payload: encode_hashes(&[m2.momentum.hash]),
    });

    expect_msgs("healthy A", &mut h0_got, &want).await;
    expect_msgs("healthy B", &mut h1_got, &want).await;

    assert!(sp.knows_block(&m1.momentum.hash) && sp.knows_block(&m2.momentum.hash));
    for tx in &txs {
        assert!(sp.knows_tx(&tx.hash));
    }

    stalled.unblock();
    expect_msgs("stalled peer", &mut stalled_got, &want).await;

    stalled.close();
    sp.stop_broadcast().await;
    hp0.stop_broadcast().await;
    hp1.stop_broadcast().await;
    pm.stop().await;
}

/// `TestBroadcastMomentumQueueFullDrops`.
#[tokio::test]
async fn broadcast_momentum_queue_full_drops() {
    let pm = new_broadcast_test_manager();
    let (stalled, mut stalled_entered, mut stalled_got) = StallingRw::new();
    let stalled_c = Arc::clone(&stalled);
    const SIZE: usize = 2;
    let (sp, mut np_discs) = add_broadcast_peer(
        &pm,
        1,
        Arc::clone(&stalled) as Arc<dyn MsgReadWriter>,
        Some(Box::new(move || stalled_c.close())),
        SIZE,
    );
    let (healthy, mut healthy_got) = RecordingRw::new();
    let (hp, _) = add_broadcast_peer(&pm, 2, healthy, None, 0);

    let mut fill = Vec::new();
    for i in 0..=SIZE {
        let m = test_momentum((i + 1) as u8);
        pm.broadcast_momentum(Arc::clone(&m), false);
        if i == 0 {
            timeout(BROADCAST_TEST_WAIT, stalled_entered.recv())
                .await
                .unwrap();
        }
        fill.push(m);
    }
    let dropped = test_momentum(100);
    pm.broadcast_momentum(Arc::clone(&dropped), true);

    assert!(!sp.knows_block(&dropped.momentum.hash));
    assert!(np_discs.try_recv().is_err());

    let mut want: Vec<SentMsg> = fill
        .iter()
        .map(|m| SentMsg {
            code: NEW_BLOCK_HASHES_MSG,
            payload: encode_hashes(&[m.momentum.hash]),
        })
        .collect();
    want.push(SentMsg {
        code: NEW_BLOCK_MSG,
        payload: encode_detailed_momentum(&dropped).unwrap(),
    });
    expect_msgs("healthy", &mut healthy_got, &want).await;

    stalled.unblock();
    expect_msgs("stalled", &mut stalled_got, &want[..fill.len()]).await;
    expect_no_msg("stalled", &mut stalled_got).await;

    pm.broadcast_momentum(Arc::clone(&dropped), false);
    expect_msgs(
        "stalled later",
        &mut stalled_got,
        &[SentMsg {
            code: NEW_BLOCK_HASHES_MSG,
            payload: encode_hashes(&[dropped.momentum.hash]),
        }],
    )
    .await;
    expect_no_msg("healthy", &mut healthy_got).await;

    stalled.close();
    sp.stop_broadcast().await;
    hp.stop_broadcast().await;
    pm.stop().await;
}

/// `TestBroadcastAnnouncementQueueFullDrops`.
#[tokio::test]
async fn broadcast_announcement_queue_full_drops() {
    let pm = new_broadcast_test_manager();
    let (stalled, mut stalled_entered, mut stalled_got) = StallingRw::new();
    let stalled_c = Arc::clone(&stalled);
    let (sp, mut np_discs) = add_broadcast_peer(
        &pm,
        1,
        Arc::clone(&stalled) as Arc<dyn MsgReadWriter>,
        Some(Box::new(move || stalled_c.close())),
        1,
    );

    let (m0, m1, dropped) = (test_momentum(1), test_momentum(2), test_momentum(3));
    pm.broadcast_momentum(Arc::clone(&m0), false);
    timeout(BROADCAST_TEST_WAIT, stalled_entered.recv())
        .await
        .unwrap();
    pm.broadcast_momentum(Arc::clone(&m1), false);
    pm.broadcast_momentum(Arc::clone(&dropped), false);

    assert!(!sp.knows_block(&dropped.momentum.hash));
    assert!(sp.knows_block(&m1.momentum.hash));
    assert!(np_discs.try_recv().is_err());

    let ann = |m: &DetailedMomentum| SentMsg {
        code: NEW_BLOCK_HASHES_MSG,
        payload: encode_hashes(&[m.momentum.hash]),
    };
    stalled.unblock();
    expect_msgs("stalled", &mut stalled_got, &[ann(&m0), ann(&m1)]).await;
    expect_no_msg("stalled", &mut stalled_got).await;
    pm.broadcast_momentum(Arc::clone(&dropped), false);
    expect_msgs("stalled", &mut stalled_got, &[ann(&dropped)]).await;

    stalled.close();
    sp.stop_broadcast().await;
    pm.stop().await;
}

/// `TestBroadcastQueueByteBudget`, with the accounting of go-zenon-v1: what is being written has
/// left the queue, and no message may exceed the budget, not even in an empty queue.
#[tokio::test]
async fn broadcast_queue_byte_budget() {
    let pm = new_broadcast_test_manager();
    let announce_size = encode_hashes(&[Hash::ZERO]).len() as i64;
    let (stalled, mut stalled_entered, _stalled_got) = StallingRw::new();
    let stalled_c = Arc::clone(&stalled);
    let (np, mut np_discs) =
        StubP2pPeer::with_disconnect(1, Some(Box::new(move || stalled_c.close())));
    let q = Arc::new(BroadcastQueue::new(100, 2 * announce_size));
    let sp = add_broadcast_peer_with_queue(
        &pm,
        np,
        Arc::clone(&stalled) as Arc<dyn MsgReadWriter>,
        Some(Arc::clone(&q)),
    );

    pm.broadcast_momentum(test_momentum(1), false);
    timeout(BROADCAST_TEST_WAIT, stalled_entered.recv())
        .await
        .unwrap();
    assert_eq!(q.queued_bytes(), 0);
    for i in 2..=3 {
        let queued = test_momentum(i);
        pm.broadcast_momentum(Arc::clone(&queued), false);
        assert!(sp.knows_block(&queued.momentum.hash), "momentum {i}");
        assert_eq!(q.queued_bytes(), i64::from(i - 1) * announce_size);
    }
    let dropped = test_momentum(4);
    pm.broadcast_momentum(Arc::clone(&dropped), false);
    assert!(!sp.knows_block(&dropped.momentum.hash));
    assert_eq!(q.queued_bytes(), 2 * announce_size);
    assert!(np_discs.try_recv().is_err());

    pm.broadcast_account_block(&test_account_block(1));
    let r = timeout(BROADCAST_TEST_WAIT, np_discs.recv())
        .await
        .expect("account block over byte budget did not disconnect")
        .unwrap();
    assert_eq!(r, DiscReason::USELESS_PEER);

    let deadline = tokio::time::Instant::now() + BROADCAST_TEST_WAIT;
    while q.queued_bytes() != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "queued bytes did not drain"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    // A message larger than the budget is refused even by an empty queue.
    let (small, mut small_got) = RecordingRw::new();
    let (np2, mut np2_discs) = StubP2pPeer::with_disconnect(2, None);
    let tiny = Arc::new(BroadcastQueue::new(100, announce_size - 1));
    let sp2 = add_broadcast_peer_with_queue(&pm, np2, small, Some(tiny));
    let big = test_momentum(9);
    pm.broadcast_momentum(Arc::clone(&big), false);
    assert!(!sp2.knows_block(&big.momentum.hash));
    assert!(np2_discs.try_recv().is_err());
    pm.broadcast_account_block(&test_account_block(2));
    let r = timeout(BROADCAST_TEST_WAIT, np2_discs.recv()).await;
    assert_eq!(
        r.expect("too large an account block did not disconnect"),
        Some(DiscReason::USELESS_PEER)
    );
    expect_no_msg("tiny budget", &mut small_got).await;

    sp.stop_broadcast().await;
    sp2.stop_broadcast().await;
    pm.stop().await;
}

/// `TestBroadcastAccountBlockQueueFullDisconnects`.
#[tokio::test]
async fn broadcast_account_block_queue_full_disconnects() {
    let pm = new_broadcast_test_manager();
    let (stalled, mut stalled_entered, mut stalled_got) = StallingRw::new();
    let stalled_c = Arc::clone(&stalled);
    const SIZE: usize = 2;
    let (sp, mut np_discs) = add_broadcast_peer(
        &pm,
        1,
        Arc::clone(&stalled) as Arc<dyn MsgReadWriter>,
        Some(Box::new(move || stalled_c.close())),
        SIZE,
    );
    let (healthy, mut healthy_got) = RecordingRw::new();
    let (hp, _) = add_broadcast_peer(&pm, 2, healthy, None, 0);

    for i in 0..=SIZE {
        pm.broadcast_account_block(&test_account_block(i as u8));
        if i == 0 {
            timeout(BROADCAST_TEST_WAIT, stalled_entered.recv())
                .await
                .unwrap();
        }
    }
    assert!(np_discs.try_recv().is_err());

    let overflow = test_account_block(100);
    pm.broadcast_account_block(&overflow);
    let r = timeout(BROADCAST_TEST_WAIT, np_discs.recv())
        .await
        .expect("overflow did not disconnect")
        .unwrap();
    assert_eq!(r, DiscReason::USELESS_PEER);
    assert!(!sp.knows_tx(&overflow.hash));

    // Later broadcast does not disconnect a second time.
    let after = test_account_block(101);
    pm.broadcast_account_block(&after);
    assert!(timeout(Duration::from_millis(50), np_discs.recv())
        .await
        .is_err());

    let mut want = Vec::new();
    for i in 0..=SIZE {
        let ab = test_account_block(i as u8);
        want.push(SentMsg {
            code: TX_MSG,
            payload: encode_account_blocks(&[ab]).unwrap(),
        });
    }
    want.push(SentMsg {
        code: TX_MSG,
        payload: encode_account_blocks(&[overflow]).unwrap(),
    });
    want.push(SentMsg {
        code: TX_MSG,
        payload: encode_account_blocks(&[after]).unwrap(),
    });
    expect_msgs("healthy", &mut healthy_got, &want).await;
    expect_no_msg("stalled", &mut stalled_got).await;

    sp.stop_broadcast().await;
    hp.stop_broadcast().await;
    pm.stop().await;
}

/// `TestStopBroadcastJoinsWriter`.
#[tokio::test]
async fn stop_broadcast_joins_writer() {
    let pm = new_broadcast_test_manager();
    let (stalled, mut stalled_entered, _stalled_got) = StallingRw::new();
    let stalled_c = Arc::clone(&stalled);
    let (sp, _discs) = add_broadcast_peer(
        &pm,
        1,
        Arc::clone(&stalled) as Arc<dyn MsgReadWriter>,
        Some(Box::new(move || stalled_c.close())),
        1,
    );
    pm.broadcast_account_block(&test_account_block(1));
    timeout(BROADCAST_TEST_WAIT, stalled_entered.recv())
        .await
        .unwrap();
    pm.broadcast_account_block(&test_account_block(2));

    sp.p2p.disconnect(DiscReason::QUITTING);
    timeout(BROADCAST_TEST_WAIT, sp.stop_broadcast())
        .await
        .expect("stop_broadcast hung");

    let tx3 = test_account_block(3);
    pm.broadcast_account_block(&tx3);
    assert!(!sp.knows_tx(&tx3.hash));
    // Idempotent second call.
    timeout(BROADCAST_TEST_WAIT, sp.stop_broadcast())
        .await
        .expect("second stop_broadcast hung");
    pm.stop().await;
}

/// `TestStopBroadcastJoinsOverflowDisconnect`.
#[tokio::test]
async fn stop_broadcast_joins_overflow_disconnect() {
    let pm = new_broadcast_test_manager();
    let (stalled, mut stalled_entered, _stalled_got) = StallingRw::new();
    let (disc_entered_tx, disc_entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let disc_tx = Mutex::with_rank(Some(disc_entered_tx), lock_rank::L6);

    let (np, _discs) = StubP2pPeer::with_disconnect(
        1,
        Some(Box::new(move || {
            if let Some(tx) = disc_tx.lock().take() {
                let _ = tx.send(());
            }
            let _ = hold_rx.recv();
        })),
    );
    let sp = add_broadcast_peer_with_queue(
        &pm,
        np,
        Arc::clone(&stalled) as Arc<dyn MsgReadWriter>,
        Some(Arc::new(BroadcastQueue::new(1, MAX_QUEUED_BROADCAST_BYTES))),
    );

    pm.broadcast_account_block(&test_account_block(1));
    timeout(BROADCAST_TEST_WAIT, stalled_entered.recv())
        .await
        .unwrap();
    pm.broadcast_account_block(&test_account_block(2));
    pm.broadcast_account_block(&test_account_block(3));

    timeout(BROADCAST_TEST_WAIT, disc_entered_rx)
        .await
        .expect("overflow did not start disconnect")
        .unwrap();
    stalled.close();

    let sp_stop1 = Arc::clone(&sp);
    let stop_task1 = tokio::spawn(async move {
        sp_stop1.stop_broadcast().await;
    });
    let sp_stop2 = Arc::clone(&sp);
    let stop_task2 = tokio::spawn(async move {
        sp_stop2.stop_broadcast().await;
    });

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !stop_task1.is_finished() && !stop_task2.is_finished(),
        "stop_broadcast returned while overflow disconnect was still running"
    );

    let _ = hold_tx.send(());
    timeout(BROADCAST_TEST_WAIT, stop_task1)
        .await
        .expect("first stop_broadcast did not return after disconnect finished")
        .unwrap();
    timeout(BROADCAST_TEST_WAIT, stop_task2)
        .await
        .expect("second concurrent stop_broadcast did not return after disconnect finished")
        .unwrap();
    pm.stop().await;
}

/// `TestHandleReleasesBroadcastWriterOnRemoval`.
#[tokio::test]
async fn handle_releases_broadcast_writer_on_removal() {
    let pm = ProtocolManager::new(1, 1, Arc::new(StubChainBridge));
    let (local, remote) = msg_pipe();
    let local_c = Arc::clone(&local);
    let (np, _discs) = StubP2pPeer::with_disconnect(7, Some(Box::new(move || local_c.close())));
    let p = pm.new_peer(u64::from(PROTOCOL_VERSIONS[0]), 1, np, local);

    let pm_h = Arc::clone(&pm);
    let p_h = Arc::clone(&p);
    let handle_task = tokio::spawn(async move { pm_h.handle(p_h).await });

    // Remote side of the handshake.
    let mut msg = remote.read_msg().await.expect("read status");
    assert_eq!(msg.code, STATUS_MSG);
    let _ = msg.discard();
    let (_, _, genesis) = pm.chainman.status().unwrap();
    let status_bytes = StatusData {
        protocol_version: PROTOCOL_VERSIONS[0],
        network_id: 1,
        td: 0,
        current_block: Hash::ZERO,
        genesis_block: genesis,
    }
    .rlp_encode_to_vec();
    send_raw(&*remote, STATUS_MSG, status_bytes)
        .await
        .expect("send status");

    let deadline = tokio::time::Instant::now() + BROADCAST_TEST_WAIT;
    while pm.peers.peer(&p.id).is_none() {
        assert!(tokio::time::Instant::now() < deadline, "peer not admitted");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    // The remote never reads again: a MsgPipe write blocks until it does.
    // Drive 4 account-block broadcasts plus a full momentum broadcast and
    // verify each call returns promptly without blocking on the stalled pipe.
    for i in 0..4u8 {
        let tx = test_account_block(i);
        let started = tokio::time::Instant::now();
        pm.broadcast_account_block(&tx);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "broadcast_account_block({i}) blocked on stalled peer"
        );
    }
    let m = test_momentum(1);
    let started = tokio::time::Instant::now();
    pm.broadcast_momentum(m, true);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "broadcast_momentum blocked on stalled peer"
    );

    // Removing the peer disconnects it, ending handle and joining the writer.
    pm.remove_peer(&p.id);
    let _ = timeout(BROADCAST_TEST_WAIT, handle_task)
        .await
        .expect("handle did not exit after remove_peer");
    assert!(
        p.broadcast_tasks_finished(),
        "broadcast writer still running after handle returned"
    );
    remote.close();
    pm.stop().await;
}

/// Regression test (M2): `broadcast_momentum(..., true)` shuffles peers so
/// repeated broadcasts over an unchanged peer set do not always select the same
/// `sqrt(N)` full-block transfer subset.
#[tokio::test]
async fn broadcast_momentum_shuffles_transfer_subset_across_peers() {
    use std::collections::HashSet;

    let pm = new_broadcast_test_manager();
    const NUM_PEERS: usize = 30;
    const ROUNDS: usize = 200;

    let mut peers = Vec::with_capacity(NUM_PEERS);
    let mut rxs = Vec::with_capacity(NUM_PEERS);
    for i in 1..=(NUM_PEERS as u8) {
        let (rw, rx) = RecordingRw::new();
        let (p, _) = add_broadcast_peer(&pm, i, rw, None, 0);
        peers.push(p);
        rxs.push(rx);
    }

    let mut distinct_subsets: HashSet<Vec<usize>> = HashSet::new();
    for round in 0..ROUNDS {
        let mut m = Momentum {
            height: 100 + round as u64,
            timestamp_unix: 1_700_000_000 + round as u64,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        ensure_momentum_wire_cache(&mut m);
        let dm = Arc::new(DetailedMomentum::new(m, Vec::new()));

        pm.broadcast_momentum(dm, true);

        let mut transfer_indices = Vec::new();
        for (idx, rx) in rxs.iter_mut().enumerate() {
            let msg = timeout(BROADCAST_TEST_WAIT, rx.recv())
                .await
                .expect("broadcast message not received")
                .expect("channel closed");
            if msg.code == NEW_BLOCK_MSG {
                transfer_indices.push(idx);
            } else {
                assert_eq!(msg.code, NEW_BLOCK_HASHES_MSG);
            }
        }
        // BroadcastMomentum sends full NEW_BLOCK_MSG to sqrt(N - 10) + 10 peers
        // when N > 10 (for N = 30: floor(sqrt(20)) + 10 = 14).
        assert_eq!(transfer_indices.len(), 14);
        distinct_subsets.insert(transfer_indices);
    }

    assert!(
        distinct_subsets.len() > 1,
        "expected multiple distinct transfer subsets across {ROUNDS} rounds, got {}",
        distinct_subsets.len()
    );

    for p in peers {
        p.stop_broadcast().await;
    }
    pm.stop().await;
}
