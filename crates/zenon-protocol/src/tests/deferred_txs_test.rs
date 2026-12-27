//! Account-blocks that come while the chain is busy (go-zenon-v1
//! `internal/protocol/reorg_admission_fence_test.go`).

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use zenon_chain::{InsertGuard, MAX_ADMISSION_REORG_WAIT};
use zenon_nom::{encode_account_blocks, AccountBlock};
use zenon_p2p::{msg_pipe, Msg, MsgPipeRw, MsgReader, MsgWriter, P2pError};

use super::StubP2pPeer;
use crate::handler::ProtocolManager;
use crate::protocol::{encode_hash_list, BLOCKS_MSG, GET_BLOCKS_MSG, STATUS_MSG, TX_MSG};
use crate::rebroadcast::tests::{key, small_momentums, Node};

/// The session of a peer, from its side.
struct Remote {
    pm: Arc<ProtocolManager>,
    app: Arc<MsgPipeRw>,
    session: JoinHandle<Result<(), P2pError>>,
}

impl Remote {
    async fn connect(node: &Node) -> Self {
        let pm = ProtocolManager::new(1, 1, Arc::new(node.f.bridge.clone()));
        let (app, net) = msg_pipe();
        let session = tokio::spawn((pm.sub_protocols[0].run)(StubP2pPeer::new(1), net));
        let status = app.read_msg().await.expect("status").read_all();
        let theirs = Msg::from_bytes(STATUS_MSG, status);
        app.write_msg(theirs).await.expect("send status");
        Self { pm, app, session }
    }

    async fn send(&self, code: u64, payload: Vec<u8>) {
        let sent = self.app.write_msg(Msg::from_bytes(code, payload));
        let sent = timeout(Duration::from_secs(3), sent).await;
        sent.expect("nobody reads").expect("send");
    }

    async fn send_blocks(&self, blocks: &[AccountBlock]) {
        self.send(TX_MSG, encode_account_blocks(blocks).unwrap())
            .await;
    }

    /// Asks for a momentum, which is only answered if the reader is not busy with something else.
    async fn is_served(&self, node: &Node) {
        let first = node.f.momentum_at(2).hash;
        self.send(GET_BLOCKS_MSG, encode_hash_list(&[first])).await;
        let answer = timeout(Duration::from_secs(3), self.app.read_msg()).await;
        let mut answer = answer.expect("no answer").expect("closed");
        assert_eq!(answer.code, BLOCKS_MSG);
        answer.read_all();
    }

    /// The peer hangs up.
    async fn leave(&mut self) {
        self.app.close();
        let ended = in_time("the end of the session", &mut self.session).await;
        ended.unwrap().expect_err("closed");
    }

    async fn end(mut self) {
        self.leave().await;
        in_time("the stop", self.pm.stop()).await;
    }
}

async fn in_time<T>(what: &str, done: impl Future<Output = T>) -> T {
    let done = timeout(Duration::from_secs(20), done).await;
    done.unwrap_or_else(|_| panic!("not in time: {what}"))
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < limit, "not in time: {what}");
        sleep(Duration::from_millis(1)).await;
    }
}

fn waiting(node: &Node) -> usize {
    node.f.chain.account_pool().admissions_waiting_on_reorg()
}

/// Begins a reorg that takes momentum 4 away.
fn begin_reorg(node: &Node) -> InsertGuard<'_> {
    let insert = node.f.chain.acquire_insert("a side chain wins");
    let target = node.f.momentum_at(3).identifier();
    node.f.bridge.rollback_side_chain(&insert, target).unwrap();
    insert
}

/// A node at momentum 4 and, for each of `users`, a block that acknowledges momentum 3.
fn at_four(users: u8) -> (Node, Vec<AccountBlock>) {
    let node = Node::at_three(users, small_momentums());
    let block = |i| node.send_with(&key(i), 21_000, Vec::new());
    let blocks = (0..users).map(block).collect();
    node.commit(&[]);
    (node, blocks)
}

/// Port of `TestReorgAdmissionFenceTxMsgReaderNeverStallsAndFiltersUnderTicket`: behind the
/// blocks there may be the answer the sync is waiting for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reorg_does_not_stop_the_reader_of_a_peer() {
    let (node, blocks) = at_four(3);
    let on_removed = node.send_with(&key(2), 21_000, Vec::new());
    let remote = Remote::connect(&node).await;

    let insert = begin_reorg(&node);
    let message = [blocks[0].clone(), on_removed.clone(), blocks[1].clone()];
    remote.send_blocks(&message).await;
    remote.is_served(&node).await;
    assert!(node.f.chain.account_pool().reorg_window_open());
    until("the blocks wait", || waiting(&node) == 1).await;
    assert!(message.iter().all(|block| !node.is_pending(block)));

    drop(insert);
    until("the last block", || node.is_pending(&blocks[1])).await;
    assert!(node.is_pending(&blocks[0]) && !node.is_pending(&on_removed));
    remote.end().await;
}

/// The same for an import: go-zenon-v1 needs no insert lock to admit a block, and a batch of the
/// sync holds it for long.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_does_not_stop_the_reader_of_a_peer() {
    let (node, _) = at_four(1);
    let remote = Remote::connect(&node).await;

    let insert = node.f.chain.acquire_insert("momentums");
    // One message for each, and each follows the one before.
    let mut blocks = vec![node.send_with(&key(0), 21_000, Vec::new())];
    for i in 0..12 {
        remote.send_blocks(&blocks[i..]).await;
        let last = blocks[i].identifier();
        blocks.push(node.send_after(last, &key(0), 21_000, Vec::new()));
    }
    blocks.pop();
    remote.is_served(&node).await;
    assert!(blocks.iter().all(|block| !node.is_pending(block)));

    drop(insert);
    let last = blocks.last().unwrap();
    until("all blocks in their order", || node.is_pending(last)).await;
    remote.end().await;
}

/// A message that comes while an earlier one is still being admitted waits behind it, even if the
/// chain is free again: its blocks may follow those.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_follows_those_that_wait() {
    let (node, blocks) = at_four(2);
    let remote = Remote::connect(&node).await;
    let first = node.send_with(&key(0), 21_000, Vec::new());
    let second = node.send_after(first.identifier(), &key(0), 21_000, Vec::new());
    // Take a while, and are refused. A test on x86 needs 10 ms for each.
    let mut forged = first.clone();
    forged.signature[0] ^= 1;
    let mut message = vec![blocks[1].clone()];
    message.extend(std::iter::repeat_n(forged, 300));
    message.push(first);

    let insert = node.f.chain.acquire_insert("momentums");
    remote.send_blocks(&message).await;
    until("the message waits", || remote.pm.deferred_tx_bytes() > 0).await;
    drop(insert);
    remote.send_blocks(std::slice::from_ref(&second)).await;
    until("the second block", || node.is_pending(&second)).await;
    remote.end().await;
}

/// Blocks that wait for the end of a reorg are given up with the peer that sent them, and with
/// the manager.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocks_that_wait_for_a_reorg_go_with_their_peer_and_with_the_manager() {
    for peer_leaves in [true, false] {
        let (node, blocks) = at_four(2);
        let mut remote = Remote::connect(&node).await;
        let insert = begin_reorg(&node);
        for block in &blocks {
            remote.send_blocks(std::slice::from_ref(block)).await;
        }
        until("the blocks wait", || waiting(&node) == 1).await;

        let begun = Instant::now();
        if peer_leaves {
            remote.leave().await;
            assert_eq!(waiting(&node), 0);
        }
        in_time("the stop", remote.pm.stop()).await;
        assert!(
            begun.elapsed() < MAX_ADMISSION_REORG_WAIT / 2,
            "peer leaves: {peer_leaves}, waited {:?}",
            begun.elapsed()
        );
        assert_eq!(waiting(&node), 0);

        drop(insert);
        sleep(Duration::from_millis(20)).await;
        assert!(blocks.iter().all(|block| !node.is_pending(block)));
    }
}

/// While a reorg runs, five messages of a peer wait: one that is tried and four behind it. The
/// others are lost, which is no fault of the peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reorg_holds_few_messages_of_a_peer() {
    let (node, blocks) = at_four(7);
    let remote = Remote::connect(&node).await;
    let insert = begin_reorg(&node);
    remote.send_blocks(&blocks[..1]).await;
    until("the first one waits", || waiting(&node) == 1).await;
    for block in &blocks[1..] {
        remote.send_blocks(std::slice::from_ref(block)).await;
    }
    remote.is_served(&node).await;

    drop(insert);
    until("the fifth", || node.is_pending(&blocks[4])).await;
    let pending = blocks.iter().filter(|block| node.is_pending(block));
    assert_eq!(pending.count(), 5);
    remote.is_served(&node).await;
    // There is room again.
    until("the first of the others", || {
        remote.pm.deferred_tx_bytes() == 0
    })
    .await;
    remote.send_blocks(&blocks[5..6]).await;
    until("the sixth", || node.is_pending(&blocks[5])).await;
    remote.end().await;
}
