//! How account-blocks reach the peers (go-zenon-v1 `internal/protocol/tx_batcher_test.go`), also
//! against messages recorded from go-zenon-v1.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{timeout, Duration};
use zenon_common::cancel::CancellationToken;
use zenon_common::crypto::hash_sha256_bytes;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::math::WireInt;
use zenon_common::types::{Address, Hash, ADDRESS_SIZE, ZNN_TOKEN_STANDARD};
use zenon_nom::{
    decode_account_blocks, encode_account_blocks, AccountBlock, DetailedMomentum, Momentum,
    BLOCK_TYPE_USER_SEND,
};
use zenon_p2p::{msg_pipe, send_raw, DiscReason, MsgReadWriter};

use super::handler_broadcast_test::{
    add_broadcast_peer, add_broadcast_peer_with_queue, RecordingRw, SentMsg, StallingRw,
    BROADCAST_TEST_WAIT,
};
use super::StubP2pPeer;
use crate::clock::{process_exit_fatal_handler, tokio_now, FatalHandler};
use crate::error::Error;
use crate::handler::ProtocolManager;
use crate::interfaces::{ChainBridge, ChainManager, GossipAdmission, InsertChainResult, TxPool};
use crate::peer::Peer;
use crate::peer_broadcast::{BroadcastQueue, MAX_QUEUED_BROADCASTS};
use crate::protocol::TX_MSG;
use crate::tx_batcher::{TxBatches, TX_BATCH_MAX_BLOCKS, TX_FLUSH_WINDOW, TX_MAX_PENDING_BLOCKS};

/// A chain that is before or after `DynamicPlasmaSpork`, and admits the gossiped blocks of odd
/// height.
#[derive(Default)]
struct SporkBridge {
    dynamic_plasma: AtomicBool,
    /// How often the spork was asked for.
    asked: AtomicUsize,
    /// The question that is not answered for as long as this names it. 0 is none.
    held: AtomicUsize,
    /// The question that panics. 0 is none.
    panics: AtomicUsize,
    /// How often the node ended for a fatal error.
    ended: AtomicUsize,
}

impl TxPool for SporkBridge {
    fn add_account_blocks(
        &self,
        blocks: &[AccountBlock],
        _cancel: &CancellationToken,
    ) -> GossipAdmission {
        let odd = |i: &usize| blocks[*i].height % 2 == 1;
        GossipAdmission {
            admitted: (0..blocks.len()).filter(odd).collect(),
            refusal: Some(Error::msg("even height")),
            ..GossipAdmission::default()
        }
    }
}

impl ChainManager for SporkBridge {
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
    fn dynamic_plasma_active(&self) -> bool {
        let question = self.asked.fetch_add(1, Ordering::SeqCst) + 1;
        while self.held.load(Ordering::SeqCst) == question {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_ne!(self.panics.load(Ordering::SeqCst), question);
        self.dynamic_plasma.load(Ordering::SeqCst)
    }
    fn insert_chain(&self, _chain: &[Arc<DetailedMomentum>]) -> InsertChainResult {
        (0, None)
    }
    fn insert_chain_moved(&self, _chain: &[Arc<DetailedMomentum>]) -> (usize, bool, Option<Error>) {
        (0, false, None)
    }
}

/// A manager that is not started, so that nothing waits for a batch until it is.
fn manager_with(
    dynamic_plasma: bool,
    window: Duration,
    max_pending: usize,
) -> (Arc<ProtocolManager>, Arc<SporkBridge>) {
    let bridge = Arc::new(SporkBridge {
        dynamic_plasma: AtomicBool::new(dynamic_plasma),
        ..SporkBridge::default()
    });
    let pm = ProtocolManager::with_tx_batches(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        tokio_now(),
        process_exit_fatal_handler(),
        None,
        TxBatches::new(window, max_pending),
    );
    (pm, bridge)
}

fn manager(dynamic_plasma: bool) -> Arc<ProtocolManager> {
    manager_with(dynamic_plasma, TX_FLUSH_WINDOW, TX_MAX_PENDING_BLOCKS).0
}

/// Block `i` of the recording (`frameTestBlock` in `zz_tx_frames_vectors_test.go.txt`).
fn recorded_block(i: usize) -> AccountBlock {
    let (mut from, mut to) = ([0u8; ADDRESS_SIZE], [0u8; ADDRESS_SIZE]);
    (from[0], to[0]) = (0x11, 0x22);
    from[16..20].copy_from_slice(&(i as u32 + 1).to_be_bytes());
    let size = if i / 100 == 1 { 16 * 1024 } else { i % 100 };
    let mut block = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        height: i as u64 + 1,
        address: Address(from),
        to_address: Address(to),
        amount: WireInt::from(i as i64),
        token_standard: ZNN_TOKEN_STANDARD,
        fused_plasma: 21_000,
        data: vec![i as u8; size],
        public_key: vec![i as u8; 32],
        signature: vec![i as u8; 64],
        ..Default::default()
    };
    block.hash = block.compute_hash();
    block
}

/// `n` blocks of one account, each on the one before it.
fn account_chain(n: u64) -> Vec<AccountBlock> {
    let mut previous_hash = Hash::ZERO;
    (1..=n)
        .map(|height| {
            let mut block = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                height,
                previous_hash,
                ..Default::default()
            };
            block.hash = block.compute_hash();
            previous_hash = block.hash;
            block
        })
        .collect()
}

fn blocks_of(msg: &SentMsg) -> Vec<AccountBlock> {
    assert_eq!(msg.code, TX_MSG);
    let blocks = decode_account_blocks(&msg.payload).expect("TxMsg");
    assert!(!blocks.is_empty(), "an empty message");
    blocks
}

async fn next_blocks(got: &mut UnboundedReceiver<SentMsg>) -> Vec<AccountBlock> {
    let msg = timeout(BROADCAST_TEST_WAIT, got.recv()).await;
    blocks_of(&msg.expect("nothing sent").expect("the peer is gone"))
}

/// Receives until `count` blocks are there and returns the size of each message.
async fn receive_in_order(got: &mut UnboundedReceiver<SentMsg>, count: u64) -> Vec<usize> {
    let mut sizes = Vec::new();
    let mut height = 0;
    while height < count {
        let blocks = next_blocks(got).await;
        for block in &blocks {
            height += 1;
            assert_eq!(block.height, height, "out of order");
        }
        sizes.push(blocks.len());
    }
    sizes
}

struct PausedPeer {
    peer: Arc<Peer>,
    rw: Arc<StallingRw>,
    entered: UnboundedReceiver<()>,
    got: UnboundedReceiver<SentMsg>,
    disconnects: UnboundedReceiver<DiscReason>,
}

/// A peer that does not read until it is unblocked.
fn paused_peer(pm: &ProtocolManager, id: u8) -> PausedPeer {
    let (rw, entered, got) = StallingRw::new();
    let closing = Arc::clone(&rw);
    let on_disconnect = Box::new(move || closing.close());
    let conn = Arc::clone(&rw) as Arc<dyn MsgReadWriter>;
    let (peer, disconnects) = add_broadcast_peer(pm, id, conn, Some(on_disconnect), 0);
    PausedPeer {
        peer,
        rw,
        entered,
        got,
        disconnects,
    }
}

/// Every message is byte for byte the one go-zenon-v1 sends: before `DynamicPlasmaSpork`, after
/// it, and after it without batches. The same for blocks that are sent again.
#[tokio::test]
async fn messages_are_those_of_go_zenon_v1() {
    let recorded = include_str!("../../tests/vectors/tx_frames.txt");
    let mut lines = recorded.lines().peekable();
    let mut mode = "";
    let mut run: Option<(Arc<ProtocolManager>, _, UnboundedReceiver<SentMsg>)> = None;
    while let Some(line) = lines.next() {
        let call: Vec<&str> = line.split(' ').collect();
        if call[0] != mode {
            mode = call[0];
            let pm = manager(!mode.ends_with("before"));
            if mode != "unbatched" {
                pm.start();
            }
            let (rw, got) = RecordingRw::new();
            let (peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
            run = Some((pm, peer, got));
        }
        let (pm, _, got) = run.as_mut().unwrap();
        let range = call[1].parse().unwrap()..call[2].parse().unwrap();
        let blocks: Vec<AccountBlock> = range
            .flat_map(|i| std::iter::repeat_n(i, if i == 260 { 2 } else { 1 }))
            .map(recorded_block)
            .collect();
        if mode.starts_with("again") {
            let reached = pm.send_again(&blocks, mode == "again-after");
            assert!(blocks.iter().all(|block| reached.contains(&block.hash)));
        } else {
            pm.broadcast_transactions(&blocks);
        }
        while let Some(frame) = lines.next_if(|line| line.starts_with("frame ")) {
            let sent = timeout(BROADCAST_TEST_WAIT, got.recv()).await;
            let sent = sent.unwrap_or_else(|_| panic!("{line}: missing {frame}"));
            let sent = sent.unwrap();
            assert_eq!(sent.code, TX_MSG);
            let digest = encode_hex(&hash_sha256_bytes(&sent.payload));
            assert_eq!(
                format!("frame {} {digest}", sent.payload.len()),
                frame,
                "{line}"
            );
        }
        // Whatever a call sends too much would show up in place of the messages of the next one.
        if lines
            .peek()
            .is_none_or(|next| !next.starts_with(&format!("{mode} ")))
        {
            let more = timeout(2 * TX_FLUSH_WINDOW, got.recv()).await;
            assert!(more.is_err(), "{line}: one message too many");
        }
    }
}

/// Without batches a burst of single blocks costs a peer that pauses for a moment its connection,
/// with them it does not
/// (`TestTxBroadcastCoalescingPreventsQueueOverflowOn2000TxBurst`).
#[tokio::test]
async fn a_burst_does_not_disconnect_a_paused_peer() {
    let single = manager(true);
    let mut paused = paused_peer(&single, 1);
    for block in &account_chain(1_500) {
        single.broadcast_transactions([block]);
    }
    let reason = timeout(BROADCAST_TEST_WAIT, paused.disconnects.recv()).await;
    assert_eq!(
        reason.expect("not disconnected"),
        Some(DiscReason::USELESS_PEER)
    );

    let batched = manager(true);
    batched.start();
    let mut paused = paused_peer(&batched, 1);
    for block in &account_chain(2_000) {
        batched.broadcast_transactions([block]);
    }
    let entered = timeout(BROADCAST_TEST_WAIT, paused.entered.recv()).await;
    entered.expect("nothing sent");
    while batched.tx_batches.waiting() > 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    paused.rw.unblock();
    let sizes = receive_in_order(&mut paused.got, 2_000).await;
    assert!(sizes.len() < MAX_QUEUED_BROADCASTS / 4, "{sizes:?}");
    assert!(sizes.iter().all(|&size| size <= TX_BATCH_MAX_BLOCKS));
    assert!(paused.disconnects.try_recv().is_err());
    batched.stop().await;
}

/// `TestTxBroadcastCoalescingSingleTxPromptFlushAndDedup`.
#[tokio::test]
async fn a_single_block_goes_out_after_the_window_and_once() {
    let pm = manager(true);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
    let block = recorded_block(42);

    let started = Instant::now();
    pm.broadcast_transactions([&block]);
    pm.broadcast_transactions([&block]);
    assert_eq!(pm.tx_batches.waiting(), 1);
    assert_eq!(next_blocks(&mut got).await, std::slice::from_ref(&block));
    let took = started.elapsed();
    assert!(took >= TX_FLUSH_WINDOW, "sent after {took:?}");

    tokio::time::sleep(2 * TX_FLUSH_WINDOW).await;
    assert!(got.try_recv().is_err(), "sent twice");
    pm.stop().await;
}

/// More blocks than may wait: the oldest go out at once, in order
/// (`TestTxBroadcastBulkEnqueueEnforcesPendingLimitAndFIFOOrder`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocks_that_find_no_room_push_out_the_oldest() {
    const TOTAL: u64 = 20_000;
    let pm = manager(true);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, mut disconnects) = add_broadcast_peer(&pm, 1, rw, None, 0);

    let sending = {
        let pm = Arc::clone(&pm);
        tokio::task::spawn_blocking(move || pm.broadcast_transactions(&account_chain(TOTAL)))
    };
    let mut most = 0;
    while !sending.is_finished() {
        most = most.max(pm.tx_batches.waiting());
        tokio::task::yield_now().await;
    }
    sending.await.expect("broadcast");
    most = most.max(pm.tx_batches.waiting());
    assert!(most <= TX_MAX_PENDING_BLOCKS, "{most} were waiting");

    receive_in_order(&mut got, TOTAL).await;
    assert!(disconnects.try_recv().is_err());
    pm.stop().await;
}

/// `overflow_races_with_worker_preserve_strict_fifo`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocks_stay_in_order_while_the_loop_sends_too() {
    const TOTAL: usize = 4_096;
    const ROOM: usize = 128;
    let (pm, _) = manager_with(true, Duration::from_millis(1), ROOM);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);

    let sending = {
        let pm = Arc::clone(&pm);
        tokio::task::spawn_blocking(move || {
            let blocks = account_chain(TOTAL as u64);
            let mut next = 0;
            while next < TOTAL {
                let step = if next.is_multiple_of(512) { 1 } else { 256 };
                let end = TOTAL.min(next + step);
                pm.broadcast_transactions(&blocks[next..end]);
                assert!(pm.tx_batches.waiting() <= ROOM);
                next = end;
            }
        })
    };
    receive_in_order(&mut got, TOTAL as u64).await;
    sending.await.expect("broadcast");
    pm.stop().await;
}

/// Several clients hand in blocks at the same time, each those of an account of its own, and there
/// is no room: every account still arrives in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_account_stays_in_order_when_many_send() {
    const SENDERS: usize = 4;
    const EACH: usize = 1_024;
    let (pm, _) = manager_with(true, Duration::from_millis(1), 32);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);

    let accounts: Vec<Vec<AccountBlock>> = (0..SENDERS)
        .map(|sender| {
            let mut blocks = account_chain(EACH as u64);
            for block in &mut blocks {
                block.nonce.data[0] = sender as u8;
                block.hash = block.compute_hash();
            }
            blocks
        })
        .collect();
    let sending: Vec<_> = accounts
        .into_iter()
        .map(|blocks| {
            let pm = Arc::clone(&pm);
            tokio::task::spawn_blocking(move || {
                for some in blocks.chunks(7) {
                    pm.broadcast_transactions(some);
                }
            })
        })
        .collect();
    let mut heights = [0; SENDERS];
    while heights != [EACH as u64; SENDERS] {
        for block in next_blocks(&mut got).await {
            let height = &mut heights[usize::from(block.nonce.data[0])];
            *height += 1;
            assert_eq!(block.height, *height, "out of order");
        }
    }
    for sender in sending {
        sender.await.expect("broadcast");
    }
    pm.stop().await;
}

/// Whoever comes while another caller is still sending the oldest blocks waits for it, even if
/// there is room by then: the blocks the other one has left are older.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_overtakes_a_caller_that_found_no_room() {
    let (pm, bridge) = manager_with(true, Duration::from_millis(1), 4);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
    let mut first = account_chain(11);
    let later = first.split_off(10);
    let broadcast = |blocks: Vec<AccountBlock>| {
        let pm = Arc::clone(&pm);
        tokio::task::spawn_blocking(move || pm.broadcast_transactions(&blocks))
    };
    let asked = |times: usize| {
        let bridge = Arc::clone(&bridge);
        async move {
            while bridge.asked.load(Ordering::SeqCst) < times {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    };

    // It has taken out the first four, and stops before it sends them.
    bridge.held.store(2, Ordering::SeqCst);
    let first = broadcast(first);
    timeout(BROADCAST_TEST_WAIT, asked(2)).await.expect("first");
    let later = broadcast(later);
    timeout(BROADCAST_TEST_WAIT, asked(3)).await.expect("later");
    tokio::time::sleep(Duration::from_millis(20)).await;
    bridge.held.store(0, Ordering::SeqCst);

    receive_in_order(&mut got, 11).await;
    first.await.expect("first");
    later.await.expect("later");
    pm.stop().await;
}

/// A manager like that of [`manager_with`], and how often it ended the node.
fn manager_that_counts_ends(max_pending: usize) -> (Arc<ProtocolManager>, Arc<SporkBridge>) {
    let bridge = Arc::new(SporkBridge {
        dynamic_plasma: AtomicBool::new(true),
        ..SporkBridge::default()
    });
    let ended = Arc::clone(&bridge);
    let fatal: FatalHandler = Arc::new(move |_, _| {
        ended.ended.fetch_add(1, Ordering::SeqCst);
    });
    let pm = ProtocolManager::with_tx_batches(
        1,
        1,
        Arc::clone(&bridge) as Arc<dyn ChainBridge>,
        tokio_now(),
        fatal,
        None,
        TxBatches::new(Duration::from_millis(1), max_pending),
    );
    (pm, bridge)
}

async fn until(what: &str, holds: impl Fn() -> bool) {
    let start = Instant::now();
    while !holds() {
        assert!(start.elapsed() < BROADCAST_TEST_WAIT, "{what}");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// A caller that found no room panics while it sends the oldest blocks. What waits is sent
/// nevertheless, and who comes later need not wait for it (the `defer` of `enqueueTxBatch`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_that_panics_does_not_stay_in_the_way() {
    const ROOM: usize = TX_BATCH_MAX_BLOCKS + 6;
    let (pm, bridge) = manager_that_counts_ends(ROOM);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);

    // It has filled the room and taken out a batch.
    bridge.panics.store(2, Ordering::SeqCst);
    let sending = {
        let pm = Arc::clone(&pm);
        let blocks = account_chain(ROOM as u64 + 1);
        tokio::task::spawn_blocking(move || pm.broadcast_transactions(&blocks))
    };
    assert!(sending.await.is_err_and(|err| err.is_panic()));

    let left = next_blocks(&mut got).await;
    let heights: Vec<u64> = left.iter().map(|block| block.height).collect();
    let first = TX_BATCH_MAX_BLOCKS as u64 + 1;
    assert_eq!(heights, (first..=ROOM as u64).collect::<Vec<_>>());
    assert_eq!(pm.tx_batches.overflowing(), 0);
    pm.stop().await;
}

/// Without the loop nothing waits for it, also if it ended because it panicked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocks_go_out_after_the_loop_panicked() {
    let (pm, bridge) = manager_that_counts_ends(TX_MAX_PENDING_BLOCKS);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
    let blocks = account_chain(2);

    bridge.panics.store(2, Ordering::SeqCst);
    pm.broadcast_transactions(&blocks[..1]);
    until("the panic ends the node", || {
        bridge.ended.load(Ordering::SeqCst) == 1
    })
    .await;
    // The node of this test goes on.
    until("the loop has ended", || !pm.tx_batches.is_running()).await;
    pm.broadcast_transactions(&blocks[1..]);
    assert_eq!(next_blocks(&mut got).await[0].height, 2);
    pm.stop().await;
}

/// A node that stops does not send all that waits first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_does_not_wait_for_the_batches() {
    let (pm, bridge) = manager_that_counts_ends(TX_MAX_PENDING_BLOCKS);
    pm.start();
    let (rw, _got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);

    // The loop is at the first of five batches when the node stops.
    bridge.held.store(2, Ordering::SeqCst);
    pm.broadcast_transactions(&account_chain(5 * TX_BATCH_MAX_BLOCKS as u64));
    until("the first batch", || {
        bridge.asked.load(Ordering::SeqCst) == 2
    })
    .await;
    let stopping = {
        let pm = Arc::clone(&pm);
        tokio::spawn(async move { pm.stop().await })
    };
    until("the node stops", || pm.quit_sync.is_cancelled()).await;
    bridge.held.store(0, Ordering::SeqCst);
    let stopped = timeout(BROADCAST_TEST_WAIT, stopping).await;
    stopped.expect("stop").expect("stop");
    assert_eq!(bridge.asked.load(Ordering::SeqCst), 2);
    assert_eq!(pm.tx_batches.waiting(), 0);
}

/// Somebody else may have sent what the loop woke up for (`runTxBroadcaster`).
#[tokio::test]
async fn nothing_is_done_for_an_empty_batch() {
    let (pm, bridge) = manager_that_counts_ends(TX_MAX_PENDING_BLOCKS);
    pm.send_next_batch();
    assert_eq!(bridge.asked.load(Ordering::SeqCst), 0);
}

/// One block at least has room, or a caller would wait for it for ever.
#[tokio::test]
async fn there_is_always_room_for_one_block() {
    let (pm, _) = manager_that_counts_ends(0);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
    // Not a task: the runtime would wait for it if it hangs.
    let sender = Arc::clone(&pm);
    std::thread::spawn(move || sender.broadcast_transactions(&account_chain(3)));
    receive_in_order(&mut got, 3).await;
    pm.stop().await;
}

/// go-zenon drops what follows a refused block in the same message, so before the spork nothing
/// waits for company (`TestTxBroadcastPreDPBypassesCoalescerForLegacyInterop`).
#[tokio::test]
async fn before_the_spork_every_block_is_a_message_sent_at_once() {
    let (pm, _) = manager_with(false, Duration::from_secs(60), TX_MAX_PENDING_BLOCKS);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
    let blocks = account_chain(10);
    pm.broadcast_transactions(&blocks[..4]);
    for block in &blocks[4..] {
        pm.broadcast_transactions([block]);
    }
    assert_eq!(pm.tx_batches.waiting(), 0);
    assert_eq!(receive_in_order(&mut got, 10).await, [1; 10]);
    pm.stop().await;
}

/// A rollback behind the spork while blocks wait: they go out before those that come next.
#[tokio::test]
async fn blocks_that_waited_when_the_spork_was_rolled_back_go_first() {
    let (pm, bridge) = manager_with(true, Duration::from_secs(60), TX_MAX_PENDING_BLOCKS);
    pm.start();
    let (rw, mut got) = RecordingRw::new();
    let (_peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
    let blocks = account_chain(10);
    pm.broadcast_transactions(&blocks[..9]);
    bridge.dynamic_plasma.store(false, Ordering::SeqCst);
    pm.broadcast_transactions(&blocks[9..]);
    assert_eq!(receive_in_order(&mut got, 10).await, [1; 10]);
    pm.stop().await;
}

/// The blocks of a large message somebody else sent to this node do not fit the queue of a peer:
/// it gets the first of them, keeps its connection and is offered the rest again
/// (`TestTxBroadcastPreDPBulkRelayDoesNotDisconnectHealthyPeer`).
#[tokio::test]
async fn before_the_spork_many_blocks_do_not_disconnect_a_peer() {
    let pm = manager(false);
    pm.start();
    let mut paused = paused_peer(&pm, 1);
    let blocks = account_chain(3_000);
    pm.broadcast_transactions(&blocks);
    assert!(paused.disconnects.try_recv().is_err());

    paused.rw.unblock();
    receive_in_order(&mut paused.got, MAX_QUEUED_BROADCASTS as u64).await;
    let mut sent = MAX_QUEUED_BROADCASTS;
    // What the writer took out of the queue before it was full.
    while let Ok(Some(more)) = timeout(Duration::from_millis(50), paused.got.recv()).await {
        sent += blocks_of(&more).len();
    }
    assert!(sent < blocks.len());
    for (i, block) in blocks.iter().enumerate() {
        assert_eq!(paused.peer.knows_tx(&block.hash), i < sent, "block {i}");
    }
    pm.broadcast_transactions(&blocks[2_999..]);
    assert_eq!(next_blocks(&mut paused.got).await, blocks[2_999..]);
    assert!(paused.disconnects.try_recv().is_err());
    pm.stop().await;

    // A peer without room for a single block is as good as gone.
    let pm = manager(false);
    let mut paused = paused_peer(&pm, 1);
    for block in &blocks[..MAX_QUEUED_BROADCASTS + 2] {
        pm.broadcast_transactions([block]);
    }
    let reason = timeout(BROADCAST_TEST_WAIT, paused.disconnects.recv()).await;
    assert_eq!(
        reason.expect("not disconnected"),
        Some(DiscReason::USELESS_PEER)
    );
}

/// The peer could not use the blocks behind one it does not have.
#[tokio::test]
async fn a_block_without_room_holds_back_those_behind_it() {
    let pm = manager(false);
    let (np, _disconnects) = StubP2pPeer::with_disconnect(1, None);
    let (rw, _entered, _got) = StallingRw::new();
    let queue = Arc::new(BroadcastQueue::new(MAX_QUEUED_BROADCASTS, 10_000));
    let peer = add_broadcast_peer_with_queue(&pm, np, rw, Some(queue));
    // Of these, only the block in the middle has 16 KiB of data.
    let blocks = [98, 99, 100, 201, 202].map(recorded_block);
    pm.broadcast_transactions(&blocks);
    let known = blocks.map(|block| peer.knows_tx(&block.hash));
    assert_eq!(known, [true, true, false, false, false]);
}

/// The third of five messages finds the queue full: the peer is disconnected, counts as knowing
/// only the blocks of the first two, and gets no empty message
/// (`TestTxBroadcastMultiBlockOverflowDoesNotEnqueueEmptyFrame`).
#[tokio::test]
async fn a_full_queue_ends_the_batch() {
    let pm = manager(true);
    let (rw, _entered, mut got) = StallingRw::new();
    let conn = Arc::clone(&rw) as Arc<dyn MsgReadWriter>;
    let (peer, mut disconnects) = add_broadcast_peer(&pm, 1, conn, None, 2);
    let blocks = account_chain(5 * TX_BATCH_MAX_BLOCKS as u64);
    pm.broadcast_transactions(&blocks);
    let known = |block: &AccountBlock| peer.knows_tx(&block.hash);
    let queued = blocks.iter().take_while(|block| known(block)).count();
    assert_eq!(queued, 2 * TX_BATCH_MAX_BLOCKS);
    assert!(!blocks[queued..].iter().any(known));
    let reason = timeout(BROADCAST_TEST_WAIT, disconnects.recv()).await;
    assert_eq!(
        reason.expect("not disconnected"),
        Some(DiscReason::USELESS_PEER)
    );
    rw.unblock();
    while let Ok(Some(msg)) = timeout(Duration::from_millis(50), got.recv()).await {
        blocks_of(&msg);
    }
}

/// A new peer hands in `blocks` as one message.
async fn hand_in(pm: &Arc<ProtocolManager>, id: u8, blocks: &[AccountBlock]) -> Arc<Peer> {
    let (local, remote) = msg_pipe();
    let peer = Arc::new(Peer::new(1, 1, StubP2pPeer::new(id), local));
    peer.start_broadcast();
    pm.peers.register(Arc::clone(&peer)).expect("register");
    let payload = encode_account_blocks(blocks).expect("encode");
    let sending = tokio::spawn(async move { send_raw(&*remote, TX_MSG, payload).await });
    pm.handle_msg(&peer).await.expect("TxMsg");
    sending.await.expect("sender").expect("write");
    peer
}

/// The blocks this node admits go on to the peers that do not have them, the ones it refuses do
/// not (`handleTxMsg`).
#[tokio::test]
async fn admitted_blocks_are_passed_on() {
    let pm = manager(true);
    let (rw, mut got) = RecordingRw::new();
    let (peer, _) = add_broadcast_peer(&pm, 2, rw, None, 0);
    let blocks = account_chain(5);
    peer.mark_transaction(blocks[2].hash);

    let sender = hand_in(&pm, 1, &blocks).await;
    // The stub admits the odd heights, and the peer has the third block.
    let passed_on = next_blocks(&mut got).await;
    assert_eq!(passed_on, [blocks[0].clone(), blocks[4].clone()]);
    assert!(blocks.iter().all(|block| sender.knows_tx(&block.hash)));
    assert!(timeout(Duration::from_millis(50), got.recv())
        .await
        .is_err());
    pm.stop().await;
}

/// A client may hand in a block again that a peer had and has lost since; a block that was passed
/// on is not sent twice (`broadcastLocalTxs`, `BroadcastTxs`).
#[tokio::test]
async fn a_block_of_a_client_goes_to_peers_that_had_it() {
    let pm = manager(true);
    let (rw, mut got) = RecordingRw::new();
    let (peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
    let block = recorded_block(1);
    peer.mark_transaction(block.hash);

    pm.broadcast_transactions([&block]);
    assert!(timeout(Duration::from_millis(50), got.recv())
        .await
        .is_err());
    pm.broadcast_account_block(&block);
    assert_eq!(next_blocks(&mut got).await, [block]);
    pm.stop().await;
}

/// With many peers only some get the blocks that are sent again, and others the next time
/// (`RotatingFanoutOver10Peers`).
#[tokio::test]
async fn blocks_that_go_out_again_go_to_other_peers_each_time() {
    let pm = manager(true);
    let block = recorded_block(0);
    let mut peers: Vec<_> = (0..14)
        .map(|id| {
            let (rw, got) = RecordingRw::new();
            (add_broadcast_peer(&pm, id, rw, None, 0).0, got)
        })
        .collect();
    let mut times = vec![0; peers.len()];
    for (pass, total) in [(1, 12), (2, 24), (3, 36)] {
        let reached = pm.send_again(std::slice::from_ref(&block), true);
        assert!(reached.contains(&block.hash));
        let started = Instant::now();
        while times.iter().sum::<usize>() < total {
            assert!(started.elapsed() < BROADCAST_TEST_WAIT, "{times:?}");
            tokio::time::sleep(Duration::from_millis(1)).await;
            for (times, (_, got)) in times.iter_mut().zip(&mut peers) {
                while let Ok(message) = got.try_recv() {
                    assert_eq!(blocks_of(&message), std::slice::from_ref(&block));
                    *times += 1;
                }
            }
        }
        assert!(times
            .iter()
            .all(|&times| times == pass || times == pass - 1));
    }
}

/// A peer that does not read gets no blocks again once its queue is half full, and stays connected.
/// Another one still gets them (`TestRebroadcastBytesCapAndCongestedPeerNotDisconnected`).
#[tokio::test]
async fn a_peer_that_lags_behind_is_left_out_of_what_is_sent_again() {
    // Limited by the number of messages, and by their size.
    for (block, limit) in [(0, 512), (150, 8 * 1024 * 1024 / (16 * 1024))] {
        let pm = manager(true);
        let block = [recorded_block(block)];
        let mut paused = paused_peer(&pm, 1);
        let mut taken = 0;
        while !pm.send_again(&block, true).is_empty() {
            taken += 1;
            assert!(taken <= limit + 1, "more than half of the queue");
        }
        assert!(taken > limit * 9 / 10, "only {taken}");
        assert!(paused.disconnects.try_recv().is_err());
        assert_eq!(pm.peers.len(), 1);

        let (rw, mut got) = RecordingRw::new();
        let (_peer, _) = add_broadcast_peer(&pm, 2, rw, None, 0);
        assert_eq!(pm.send_again(&block, true).len(), 1);
        assert_eq!(next_blocks(&mut got).await, block);
        // New blocks have the other half.
        pm.broadcast_transactions(&[recorded_block(1)]);
        assert!(paused.peer.knows_tx(&recorded_block(1).hash));
        assert!(paused.disconnects.try_recv().is_err());
    }
}
