//! Pending blocks go out again (go-zenon-v1 `internal/protocol/dp_liveness_test.go`), by rules
//! recorded from go-zenon-v1. The messages are checked in `tests/tx_batcher_test.rs`.

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{timeout, Duration};
use zenon_abi::definition::{PlasmaVariables, Spork};
use zenon_chain::Genesis;
use zenon_common::cancel::CancellationToken;
use zenon_common::math::U256;
use zenon_common::params::{ProtocolParams, DEFAULT_UNCOMMITTED_USER_BLOCK_TTL};
use zenon_common::time::Clock;
use zenon_common::types::{Address, HashHeight, BRIDGE_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_genesis::mock::{embedded_genesis, MockKeyPair, USER1, USER2};
use zenon_genesis::{GenesisConfig, GenesisFusionInfo, SporkConfig};
use zenon_nom::{
    decode_account_blocks, encode_account_blocks, AccountBlockTransaction, MomentumContent,
    BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_p2p::{msg_pipe, Msg, MsgWriter};
use zenon_store::Patch;

use super::*;
use crate::chain_bridge::tests::BridgeFixture;
use crate::downloader::SyncPeer;
use crate::interfaces::{ChainBridge, ChainManager, TxPool};
use crate::peer::Peer;
use crate::tests::handler_broadcast_test::{
    add_broadcast_peer, RecordingRw, SentMsg, BROADCAST_TEST_WAIT,
};
use crate::tests::StubP2pPeer;

/// The plasma of a send without data.
const SEND: u64 = 21_000;

#[test]
fn rules_are_those_of_go_zenon_v1() {
    let recorded = include_str!("../../tests/vectors/rebroadcast.txt");
    let mut kinds = HashSet::new();
    for line in recorded.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        kinds.insert(fields[0]);
        let number = |i: usize| fields[i].parse::<u64>().unwrap();
        match fields[0] {
            "cooldown" => assert_eq!(cooldown(number(1) as u8), number(2), "{line}"),
            "limits" => {
                let limits = Limits {
                    blocks_per_account: number(2) as usize,
                    blocks: number(3) as usize,
                    bytes: number(4) as usize,
                };
                assert_eq!(Limits::new(number(1)), limits, "{line}");
            }
            "due" => {
                let head = UncommittedHeadPeek {
                    address: USER1.address,
                    hash: Hash::ZERO,
                    height: 1,
                    momentum_acknowledged: HashHeight::default(),
                    fused_plasma: 0,
                    difficulty: 0,
                    base_plasma: 0,
                    admitted_at_height: number(1),
                    rebroadcast_last_sent: number(5),
                    rebroadcast_attempts: number(6) as u8,
                };
                let price = PriceChange {
                    dropped: number(3) == 1,
                    reached: number(4) == 1,
                };
                let due: String = (0..fields[7].len() as u64)
                    .map(|frontier| u8::from(is_due(&head, frontier, number(2), price)))
                    .map(|due| char::from(b'0' + due))
                    .collect();
                assert_eq!(due, fields[7], "{line}");
            }
            _ => panic!("{line}"),
        }
    }
    assert_eq!(kinds.len(), 3);
}

/// Key pair `i` of the tests, with fused plasma in [`genesis`].
pub(crate) fn key(i: u8) -> MockKeyPair {
    MockKeyPair::from_seed([i; 32])
}

/// A chain on which `users` keys have plasma. `DynamicPlasmaSpork` is active from momentum 2 if
/// there are `variables`.
fn genesis(users: u8, variables: Option<PlasmaVariables>) -> GenesisConfig {
    let mut genesis = embedded_genesis().clone();
    let plasma = genesis.plasma_config.as_mut().unwrap();
    plasma.fusions.extend((0..users).map(|i| {
        Some(GenesisFusionInfo {
            owner: USER1.address,
            id: Hash::ZERO,
            amount: U256::from_u64(10_000 * 100_000_000),
            expiration_height: 0,
            beneficiary: key(i).address,
        })
    }));
    if variables.is_some() {
        plasma.variables = variables;
        genesis.spork_config = Some(SporkConfig {
            sporks: Some(vec![Some(Spork {
                id: ProtocolParams::default().spork_ids.dynamic_plasma.spork_id,
                name: "dynamic plasma".into(),
                description: "".into(),
                activated: true,
                enforcement_height: 0,
            })]),
        });
    }
    genesis
}

/// Variables with which five sends in a momentum raise the price by a tenth, and an empty one
/// lowers it by a twentieth.
pub(crate) fn small_momentums() -> PlasmaVariables {
    PlasmaVariables {
        max_base_plasma_in_momentum: 210_000,
        fused_plasma_target: SEND,
        pow_plasma_target: SEND,
        max_price_change_percent: 10,
        price_change_denominator: 20,
    }
}

/// A node with one peer that takes everything.
pub(crate) struct Node {
    pub(crate) f: BridgeFixture,
    pm: Arc<ProtocolManager>,
    got: UnboundedReceiver<SentMsg>,
    peer: Arc<Peer>,
}

impl Node {
    fn new(users: u8, variables: Option<PlasmaVariables>) -> Self {
        let f = BridgeFixture::with_genesis(&genesis(users, variables));
        let bridge = Arc::new(f.bridge.clone()) as Arc<dyn ChainBridge>;
        let pm = ProtocolManager::new(1, 1, bridge);
        let (rw, got) = RecordingRw::new();
        let (peer, _) = add_broadcast_peer(&pm, 1, rw, None, 0);
        Self { f, pm, got, peer }
    }

    /// The same with momentums 2 and 3, the first ones that need `DynamicPlasmaSpork`.
    pub(crate) fn at_three(users: u8, variables: PlasmaVariables) -> Self {
        let node = Self::new(users, Some(variables));
        node.commit(&[]);
        assert_eq!(node.commit(&[]).momentum.next_fusion_price, 1_000);
        node
    }

    fn frontier(&self) -> Momentum {
        let store = self.f.chain.get_frontier_momentum_store().unwrap();
        store.get_frontier_momentum().unwrap().unwrap()
    }

    /// The next block of `from`, which pays `fused` plasma.
    pub(crate) fn send_with(&self, from: &MockKeyPair, fused: u64, data: Vec<u8>) -> AccountBlock {
        let pool = self.f.chain.account_pool();
        let store = pool.get_frontier_account_store(from.address);
        self.send_after(store.identifier().unwrap(), from, fused, data)
    }

    /// The block of `from` that follows `previous`, which the node need not have.
    pub(crate) fn send_after(
        &self,
        previous: HashHeight,
        from: &MockKeyPair,
        fused: u64,
        data: Vec<u8>,
    ) -> AccountBlock {
        let mut block = AccountBlock {
            version: 1,
            chain_identifier: self.f.chain.chain_identifier(),
            block_type: BLOCK_TYPE_USER_SEND,
            previous_hash: previous.hash,
            height: previous.height + 1,
            momentum_acknowledged: self.frontier().identifier(),
            address: from.address,
            to_address: USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            data,
            fused_plasma: fused,
            public_key: from.public.to_vec(),
            ..AccountBlock::default()
        };
        block.hash = block.compute_hash();
        block.signature = from.sign(block.hash.bytes()).to_vec();
        block
    }

    /// Admits blocks that came in a message, and returns how many got in.
    pub(crate) fn admit(&self, blocks: &[AccountBlock]) -> usize {
        let admission = self
            .f
            .bridge
            .add_account_blocks(blocks, &CancellationToken::new());
        admission.admitted.len()
    }

    /// `count` pending blocks of `from`.
    pub(crate) fn pending(
        &self,
        from: &MockKeyPair,
        count: usize,
        fused: u64,
    ) -> Vec<AccountBlock> {
        let admit = |_| {
            let block = self.send_with(from, fused, Vec::new());
            assert_eq!(self.admit(std::slice::from_ref(&block)), 1);
            block
        };
        (0..count).map(admit).collect()
    }

    pub(crate) fn is_pending(&self, block: &AccountBlock) -> bool {
        let pool = self.f.chain.account_pool();
        pool.has_uncommitted_block(block.address, block.identifier())
    }

    /// Puts a block into the pool that nobody has executed.
    fn seed(&self, block: AccountBlock) {
        let insert = self.f.chain.acquire_insert("seed");
        let transaction = AccountBlockTransaction::new(block, Patch::default());
        self.f
            .chain
            .add_account_block_transaction(&insert, transaction)
            .unwrap();
    }

    /// The next momentum, with `chosen` pending blocks, as a pillar makes it.
    pub(crate) fn commit(&self, chosen: &[AccountBlock]) -> Arc<DetailedMomentum> {
        let chain = &self.f.chain;
        let store = chain.get_frontier_momentum_store().unwrap();
        let previous = store.get_frontier_momentum().unwrap().unwrap();
        let mut blocks: Vec<AccountBlock> = chain
            .get_all_uncommitted_account_blocks()
            .into_iter()
            .filter(|block| chosen.iter().any(|chosen| chosen.hash == block.hash))
            .collect();
        assert_eq!(blocks.len(), chosen.len());
        blocks.sort_by_key(AccountBlock::header);
        let mut momentum = Momentum {
            version: 1,
            chain_identifier: chain.chain_identifier(),
            previous_hash: previous.hash,
            height: previous.height + 1,
            timestamp_unix: previous.timestamp_unix + 10,
            content: MomentumContent::new(&blocks),
            ..Momentum::default()
        };
        if store
            .is_spork_active(&ProtocolParams::default().spork_ids.dynamic_plasma)
            .unwrap()
        {
            let plasma = DynamicPlasma::new(&previous, store.get_plasma_variables().unwrap());
            let used = plasma.compute_total_base_plasma(blocks.iter());
            momentum.version = DYNAMIC_PLASMA_MOMENTUM_VERSION;
            momentum.next_fusion_price = plasma.next_fusion_price(used.fusion);
            momentum.next_work_price = plasma.next_work_price(used.pow);
        }
        assert!(momentum.timestamp_unix < self.f.clock.now_unix() as u64);
        momentum.ensure_cache();
        let mut detailed = DetailedMomentum::new(momentum, blocks);
        let sign = |msg: &[u8]| {
            Ok((
                USER1.sign(msg).to_vec(),
                USER1.address,
                USER1.public.to_vec(),
            ))
        };
        let insert = chain.acquire_insert("test momentum");
        let transaction = self
            .f
            .supervisor
            .generate_momentum(&mut detailed, Some(&sign))
            .unwrap();
        let changes = transaction.changes.clone();
        chain
            .add_momentum_transaction(&insert, transaction)
            .unwrap();
        chain
            .update_cache(&insert, &detailed, changes.as_ref())
            .unwrap();
        Arc::new(detailed)
    }

    /// Commits a momentum with one more block of each of `fillers`, which pay `fused`, and returns
    /// the price after it.
    fn commit_filled(
        &self,
        fillers: std::ops::Range<u8>,
        fused: u64,
    ) -> (Arc<DetailedMomentum>, u64) {
        let blocks: Vec<AccountBlock> = fillers
            .flat_map(|i| self.pending(&key(i), 1, fused))
            .collect();
        let momentum = self.commit(&blocks);
        let price = momentum.momentum.next_fusion_price;
        (momentum, price)
    }

    fn insert(&self, momentums: &[Arc<DetailedMomentum>]) {
        let (_, err) = self.f.bridge.insert_chain(momentums);
        assert!(err.is_none(), "{err:?}");
        let top = momentums.last().unwrap().momentum.identifier();
        assert_eq!(self.frontier().identifier(), top);
    }

    fn pass(&self) -> usize {
        self.pm.rebroadcast_due_blocks()
    }

    /// The blocks of the next message.
    async fn receive(&mut self) -> Vec<AccountBlock> {
        let message = timeout(BROADCAST_TEST_WAIT, self.got.recv()).await;
        let message = message.expect("nothing sent").expect("the peer is gone");
        assert_eq!(message.code, TX_MSG);
        decode_account_blocks(&message.payload).unwrap()
    }

    fn expect_nothing_sent(&mut self) {
        assert!(self.got.try_recv().is_err());
    }
}

fn hashes(blocks: &[AccountBlock]) -> Vec<Hash> {
    blocks.iter().map(|block| block.hash).collect()
}

/// The plasma numbers of a block are not under its hash, and a node works them out itself. It still
/// passes a block on with those that came with it, whatever they are; only what it sends again
/// from its pool has its own (`handleTxMsg`, seen on a node of go-zenon-v1).
#[tokio::test]
async fn a_block_is_passed_on_as_it_came() {
    let mut node = Node::at_three(3, small_momentums());
    for (i, plasma) in [0, SEND, u64::MAX].into_iter().enumerate() {
        let mut block = node.send_with(&key(i as u8), SEND, Vec::new());
        block.base_plasma = plasma;
        block.total_plasma = plasma;
        let sent = encode_account_blocks(std::slice::from_ref(&block)).unwrap();

        let (remote, local) = msg_pipe();
        let sender = Arc::new(Peer::new(1, 1, StubP2pPeer::new(2), local));
        let message = Msg::with_declared_size(TX_MSG, sent.len() as u32, sent.clone());
        let (written, served) =
            tokio::join!(remote.write_msg(message), node.pm.handle_msg(&sender));
        written.unwrap();
        served.unwrap();

        let message = timeout(BROADCAST_TEST_WAIT, node.got.recv()).await;
        let message = message.expect("nothing sent").expect("the peer is gone");
        assert_eq!((message.code, message.payload), (TX_MSG, sent));
        let pool = node.f.chain.account_pool();
        let pending = pool.get_uncommitted_account_blocks_by_address(block.address);
        assert_eq!(
            (pending[0].base_plasma, pending[0].total_plasma),
            (SEND, SEND)
        );
    }
}

/// A node that is ahead refuses blocks at the price they were made for. Nobody would send them
/// again, and the pillars would never have them, if the node that took them did not do it once the
/// price is low enough (`TestDynamicPlasmaMultiMomentumRaceRebroadcastRecovery`).
#[tokio::test]
async fn blocks_refused_at_a_higher_price_come_again_when_it_falls() {
    let alice = key(0);
    let mut a = Node::new(6, Some(small_momentums()));
    let b = Node::new(6, Some(small_momentums()));
    let first = b.pending(&alice, 1, SEND);
    let m2 = b.commit(&first);
    let (m3, price) = b.commit_filled(1..6, SEND);
    assert_eq!(price, 1_100);
    a.insert(&[m2, m3]);
    let (m4, price) = b.commit_filled(1..6, 23_100);
    assert_eq!(price, 1_210);
    let (m5, price) = b.commit_filled(1..6, 25_410);
    assert_eq!(price, 1_331);

    let blocks = a.pending(&alice, 3, 23_100);
    a.pm.broadcast_transactions(&blocks);
    assert_eq!(b.admit(&a.receive().await), 0);

    a.insert(&[m4, m5]);
    assert_eq!(a.pass(), 0);
    for want in [1_264, 1_200, 1_140, 1_083] {
        assert_eq!(a.pass(), 0);
        let momentum = b.commit(&[]);
        assert_eq!(momentum.momentum.next_fusion_price, want);
        a.insert(&[momentum]);
    }
    a.expect_nothing_sent();
    assert_eq!(a.pass(), 3);
    let again = a.receive().await;
    assert_eq!(hashes(&again), hashes(&blocks));
    assert_eq!(b.admit(&again), 3);

    a.insert(&[b.commit(&blocks)]);
    assert!(!a
        .f
        .chain
        .account_pool()
        .has_uncommitted_blocks(alice.address));
    assert_eq!(a.pass(), 0);
}

/// A peer that came after a block was passed on gets it when it has waited for two momentums,
/// from a node that runs (`TestPeriodicRebroadcastHealsMissedPeerWithoutPriceDrop`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_node_sends_blocks_again_by_itself() {
    let mut node = Node::at_three(1, PlasmaVariables::defaults());
    node.pm.start();
    let block = node.pending(&key(0), 1, SEND);
    node.commit(&[]);
    tokio::time::sleep(Duration::from_millis(80)).await;
    node.expect_nothing_sent();
    node.commit(&[]);
    assert_eq!(hashes(&node.receive().await), hashes(&block));
    node.pm.stop().await;

    // Stopped, it has nobody to wake any more.
    let rebroadcaster = &node.f.bridge.rebroadcaster;
    assert!(rebroadcaster.listener.lock().is_none());
}

/// Only a momentum that leaves blocks of users pending wakes the one that sends them.
#[tokio::test]
async fn a_momentum_that_leaves_nothing_wakes_nobody() {
    let node = Node::at_three(1, PlasmaVariables::defaults());
    let is_woken = |wake: &Arc<Notify>| {
        let wake = Arc::clone(wake);
        async move {
            timeout(Duration::from_millis(1), wake.notified())
                .await
                .is_ok()
        }
    };
    let (first, second) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    node.f
        .bridge
        .notify_after_momentum(Some(Arc::clone(&first)));
    let block = node.pending(&key(0), 1, SEND);
    node.commit(&block);
    assert!(!is_woken(&first).await);
    node.pending(&key(0), 1, SEND);
    node.commit(&[]);
    assert!(is_woken(&first).await);

    node.f
        .bridge
        .notify_after_momentum(Some(Arc::clone(&second)));
    node.commit(&[]);
    assert!(!is_woken(&first).await && is_woken(&second).await);
    node.f.bridge.notify_after_momentum(None);
    node.commit(&[]);
    assert!(!is_woken(&second).await);
}

/// One pass sends 64 blocks and 8 of an account, and the next one goes on with the other accounts
/// (`TestRebroadcastBoundsFairnessBackoffAndPeerHeadroom`).
#[tokio::test]
async fn accounts_take_turns() {
    let mut node = Node::at_three(12, PlasmaVariables::defaults());
    for i in 0..12 {
        node.pending(&key(i), 10, SEND);
    }
    node.commit(&[]);
    assert_eq!(node.pass(), 0);
    node.commit(&[]);

    let accounts = |blocks: &[AccountBlock]| {
        let mut accounts: Vec<Address> = Vec::new();
        for blocks in blocks.chunks(8) {
            let (address, first) = (blocks[0].address, blocks[0].height);
            for (i, block) in blocks.iter().enumerate() {
                assert_eq!((block.address, block.height), (address, first + i as u64));
            }
            accounts.push(address);
        }
        accounts
    };
    assert_eq!(node.pass(), 64);
    let first = accounts(&node.receive().await);
    node.commit(&[]);
    assert_eq!(node.pass(), 32);
    let second = accounts(&node.receive().await);
    let mut all = [first.clone(), second].concat();
    assert_eq!(all.len(), 12);
    all.dedup();
    assert!(all.is_sorted() && all.len() == 12, "{all:?}");
    // The momentum before the pause ends, and the one that ends it for the first ones.
    node.commit(&[]);
    assert_eq!(node.pass(), 0);
    node.commit(&[]);
    assert_eq!(node.pass(), 64);
    assert_eq!(accounts(&node.receive().await), first);
    node.expect_nothing_sent();
}

/// (`TestRebroadcastBytesCapAndCongestedPeerNotDisconnected`)
#[tokio::test]
async fn a_pass_is_limited_by_its_bytes() {
    let mut node = Node::at_three(24, PlasmaVariables::defaults());
    for i in 0..24 {
        let block = node.send_with(&key(i), 1_200_000, vec![i; 16 * 1024]);
        assert_eq!(node.admit(&[block]), 1);
    }
    node.commit(&[]);
    node.commit(&[]);
    let sent = node.pass();
    assert_eq!(sent, 15);
    let message = timeout(BROADCAST_TEST_WAIT, node.got.recv()).await;
    let message = message.expect("nothing sent").unwrap();
    assert!(message.payload.len() <= 256 * 1024);
    assert_eq!(decode_account_blocks(&message.payload).unwrap().len(), sent);
    node.commit(&[]);
    assert_eq!(node.pass(), 24 - sent);
}

/// A block that is too large for any pass does not end one (`TestRebroadcastOversizedHeadDoesNotStarveOtherAccounts`).
#[tokio::test]
async fn a_block_that_is_too_large_is_left_out() {
    let mut node = Node::new(2, None);
    let (mut large, mut small) = (key(0), key(1));
    if large.address > small.address {
        std::mem::swap(&mut large, &mut small);
    }
    let mut block = node.send_with(&large, 52_500, vec![0; 256 * 1024 + 1024]);
    block.to_address = BRIDGE_CONTRACT;
    block.base_plasma = 52_500;
    block.hash = block.compute_hash();
    node.seed(block);
    let small = node.pending(&small, 1, SEND);
    for _ in 0..6 {
        node.commit(&[]);
    }
    assert_eq!(node.pass(), 1);
    assert_eq!(hashes(&node.receive().await), hashes(&small));
}

/// (`TestRebroadcastResubmissionAfterTTLEvictionPropagates`)
#[tokio::test]
async fn attempts_end_and_begin_again_when_the_block_does() {
    let mut node = Node::at_three(1, PlasmaVariables::defaults());
    let block = node.pending(&key(0), 1, SEND);
    let mut sent_at = Vec::new();
    for _ in 0..DEFAULT_UNCOMMITTED_USER_BLOCK_TTL {
        assert!(node.is_pending(&block[0]));
        let height = node.commit(&[]).momentum.height;
        if node.pass() == 1 {
            assert_eq!(hashes(&node.receive().await), hashes(&block));
            sent_at.push(height);
        }
    }
    let pauses: Vec<u64> = sent_at.windows(2).map(|w| w[1] - w[0]).collect();
    assert_eq!(sent_at[0], 5);
    assert_eq!(pauses[..3], [3, 6, 12]);
    assert_eq!(pauses[3..], [24; 12]);
    assert!(!node.is_pending(&block[0]));

    node.commit(&[]);
    assert_eq!(node.admit(&block), 1);
    node.commit(&[]);
    assert_eq!(node.pass(), 0);
    node.commit(&[]);
    assert_eq!(node.pass(), 1);
}

/// The blocks behind the first one of an account go out with it at its expense
/// (`TestRebroadcastTailBlocksPreserveFreshAttemptBudget`).
#[tokio::test]
async fn attempts_are_counted_for_the_first_block_only() {
    let mut node = Node::at_three(1, PlasmaVariables::defaults());
    let blocks = node.pending(&key(0), 2, SEND);
    let mut sent_at = Vec::new();
    while node.frontier().height < 26 {
        node.commit(&[]);
        if node.pass() != 0 {
            assert_eq!(hashes(&node.receive().await), hashes(&blocks));
            sent_at.push(node.frontier().height);
        }
    }
    assert_eq!(sent_at, [5, 8, 14, 26]);
    node.commit(&blocks[..1]);
    assert_eq!(node.pass(), 1);
    assert_eq!(hashes(&node.receive().await), hashes(&blocks[1..]));
}

/// A block that pays enough again does not wait for the end of the pause, but does so when the
/// price falls further (`TestRebroadcastNewlyEligiblePriceDropBypassesCooldownWithoutSpam`).
#[tokio::test]
async fn a_block_that_pays_enough_again_does_not_wait() {
    let node = Node::at_three(6, small_momentums());
    node.pending(&key(0), 1, 23_100);
    let steps = [
        (5, SEND, 1_100, 0),
        (0, 0, 1_045, 1),
        (5, 23_100, 1_149, 0),
        (0, 0, 1_091, 1),
        (0, 0, 1_036, 0),
    ];
    for (fillers, fused, price, sent) in steps {
        assert_eq!(node.commit_filled(1..1 + fillers, fused).1, price);
        assert_eq!(node.pass(), sent, "at {price}");
    }
}

/// Prices are compared with those of the last pass as well, which may be some momentums ago.
#[tokio::test]
async fn a_price_that_fell_between_two_passes_counts() {
    let node = Node::at_three(6, small_momentums());
    node.pending(&key(0), 1, 23_100);
    let mut sent = 0;
    while node.frontier().height < 26 {
        node.commit(&[]);
        sent += node.pass();
    }
    assert_eq!(sent, 4);
    // The pause is 24 momentums now.
    assert_eq!(node.commit_filled(1..6, SEND).1, 1_100);
    assert_eq!(node.commit_filled(1..6, 23_100).1, 1_210);
    assert_eq!(node.pass(), 0);
    for price in [1_149, 1_091, 1_036] {
        assert_eq!(node.commit(&[]).momentum.next_fusion_price, price);
    }
    assert_eq!(node.pass(), 1);
}

/// A price is lower than before once, not in every pass until the next momentum.
#[tokio::test]
async fn a_momentum_lowers_the_price_once() {
    let node = Node::at_three(6, small_momentums());
    assert_eq!(node.commit_filled(1..6, SEND).1, 1_100);
    node.pending(&key(0), 1, 23_100);
    node.commit(&[]);
    let due = || {
        node.f
            .bridge
            .rebroadcaster
            .due_blocks()
            .unwrap()
            .blocks
            .len()
    };
    assert_eq!((due(), due()), (1, 0));
    node.commit(&[]);
    assert_eq!(due(), 1);
}

/// Has the pool miss what happens to the chain from here on, as it does for a moment after every
/// momentum.
fn pool_hears_no_more(node: &Node) {
    let pool = node.f.chain.account_pool() as Arc<dyn MomentumEventListener>;
    assert!(node.f.chain.is_registered(&pool));
    node.f.chain.unregister(&pool);
}

fn due_blocks(node: &Node) -> (Vec<Hash>, Vec<Address>) {
    let due = node.f.bridge.rebroadcaster.due_blocks().unwrap();
    let heads = due.heads.iter().map(|head| head.address).collect();
    (hashes(&due.blocks), heads)
}

/// A momentum can be read before the pool has dropped its blocks.
#[tokio::test]
async fn blocks_that_are_confirmed_by_now_are_not_sent_again() {
    let node = Node::at_three(2, small_momentums());
    let confirmed = node.pending(&key(0), 1, 23_100);
    let open = node.pending(&key(1), 1, 23_100);
    node.commit(&[]);
    pool_hears_no_more(&node);
    node.commit(&confirmed);
    assert!(node.is_pending(&confirmed[0]));
    assert_eq!(due_blocks(&node), (hashes(&open), vec![open[0].address]));
}

/// The pool keeps blocks whose acknowledged momentum it could not check. No momentum can have
/// them if that is not on the chain, nor the blocks behind them.
#[tokio::test]
async fn blocks_that_acknowledge_another_chain_are_not_sent_again() {
    let node = Node::at_three(2, small_momentums());
    pool_hears_no_more(&node);
    let elsewhere = |from: &MockKeyPair| {
        let mut block = node.send_with(from, 23_100, Vec::new());
        block.momentum_acknowledged.hash = Hash([7; 32]);
        block.hash = block.compute_hash();
        let transaction = AccountBlockTransaction::new(block, Patch::default());
        let insert = node.f.chain.acquire_insert("elsewhere");
        let chain = &node.f.chain;
        chain
            .force_add_account_block_transaction(&insert, transaction)
            .unwrap();
    };
    elsewhere(&key(0));
    let open = node.pending(&key(1), 2, 23_100);
    elsewhere(&key(1));
    node.commit(&[]);
    node.commit(&[]);
    assert_eq!(due_blocks(&node), (hashes(&open), vec![open[0].address]));
}

/// Before `DynamicPlasmaSpork` a block waits for six momentums, and goes alone (`PreDPCadence6`).
#[tokio::test]
async fn before_the_spork_blocks_wait_longer_and_go_alone() {
    let mut node = Node::new(1, None);
    node.commit(&[]);
    let blocks = node.pending(&key(0), 2, SEND);
    for _ in 1..6 {
        node.commit(&[]);
        assert_eq!(node.pass(), 0);
    }
    node.commit(&[]);
    assert_eq!(node.pass(), 2);
    for block in &blocks {
        assert_eq!(hashes(&node.receive().await), [block.hash]);
    }
}

/// (`ChainOver8DrainAndRollbackRecovery`)
#[tokio::test]
async fn a_rollback_behind_the_last_attempt_ends_the_pause() {
    let mut node = Node::at_three(1, PlasmaVariables::defaults());
    let blocks = node.pending(&key(0), 12, SEND);
    node.commit(&[]);
    node.commit(&[]);
    assert_eq!(node.pass(), 8);
    assert_eq!(hashes(&node.receive().await), hashes(&blocks[..8]));
    node.commit(&blocks[..8]);
    assert_eq!(node.pass(), 4);
    assert_eq!(hashes(&node.receive().await), hashes(&blocks[8..]));
    let mut below = HashHeight::default();
    for sent in [0, 0, 4] {
        below = node.frontier().identifier();
        node.commit(&[]);
        assert_eq!(node.pass(), sent);
    }

    let insert = node.f.chain.acquire_insert("a side chain wins");
    node.f.chain.rollback_to(&insert, below).unwrap();
    assert_eq!(node.pass(), 0, "in the middle of a reorg");
    node.f.chain.rollback_cache_to(&insert, below).unwrap();
    drop(insert);
    assert_eq!(node.frontier().identifier(), below);
    assert_eq!(node.pass(), 4);
}

/// A node that is far behind does not know what is pending elsewhere, one that misses a momentum
/// does.
#[tokio::test]
async fn a_node_that_catches_up_sends_nothing_again() {
    let node = Node::at_three(1, PlasmaVariables::defaults());
    node.pending(&key(0), 1, SEND);
    node.commit(&[]);
    node.commit(&[]);
    let height = node.frontier().height;
    let peer = Arc::clone(&node.peer) as Arc<dyn SyncPeer>;
    node.pm.downloader().register_peer(peer);
    node.peer.set_td(height + 2);
    assert_eq!(node.pm.sync_info().state, SyncState::Syncing);
    assert_eq!(node.pass(), 0);
    node.peer.set_td(height + 1);
    assert_eq!(node.pm.sync_info().state, SyncState::Syncing);
    assert_eq!(node.pass(), 1);
}

/// However many accounts there are, none gets more than 16 attempts
/// (`TestRebroadcastLifetimeAttemptCapAcrossHighAccountCount`).
#[tokio::test]
async fn attempts_are_counted_for_every_account() {
    const ACCOUNTS: usize = 5_000;
    let node = Node::new(1, None);
    let template = node.send_with(&key(0), SEND, Vec::new());
    let heads: Vec<UncommittedHeadRef> = (1..=ACCOUNTS)
        .map(|i| {
            let mut address = [0; 20];
            address[18..].copy_from_slice(&(i as u16).to_be_bytes());
            let mut block = AccountBlock {
                address: Address(address),
                base_plasma: SEND,
                ..template.clone()
            };
            block.hash = block.compute_hash();
            let head = UncommittedHeadRef {
                address: block.address,
                hash: block.hash,
            };
            node.seed(block);
            head
        })
        .collect();
    let pool = node.f.chain.account_pool();
    for _ in 1..MAX_ATTEMPTS {
        pool.record_uncommitted_head_rebroadcasts(&heads, 1, MAX_ATTEMPTS);
    }
    for _ in 0..25 {
        node.commit(&[]);
    }
    let rebroadcaster = &node.f.bridge.rebroadcaster;
    let mut sent = HashSet::new();
    loop {
        let due = rebroadcaster.due_blocks().unwrap();
        if due.blocks.is_empty() {
            break;
        }
        assert!(due.blocks.len() <= 64);
        for block in &due.blocks {
            assert!(sent.insert(block.hash), "17 attempts");
        }
        rebroadcaster.sent(&due, &|_| true);
    }
    assert_eq!(sent.len(), ACCOUNTS);
    for _ in 0..25 {
        node.commit(&[]);
    }
    assert!(rebroadcaster.due_blocks().unwrap().blocks.is_empty());
}

/// Attempts are only counted for blocks that a peer took, and the turn of the others is not over.
#[tokio::test]
async fn blocks_that_reach_nobody_stay_due() {
    let node = Node::at_three(3, PlasmaVariables::defaults());
    for i in 0..3 {
        node.pending(&key(i), 1, SEND);
    }
    node.commit(&[]);
    node.commit(&[]);
    let rebroadcaster = &node.f.bridge.rebroadcaster;
    let due = rebroadcaster.due_blocks().unwrap();
    assert_eq!(due.blocks.len(), 3);
    rebroadcaster.sent(&due, &|_| false);
    assert_eq!(rebroadcaster.due_blocks().unwrap().heads, due.heads);
    let second = due.heads[1];
    rebroadcaster.sent(&due, &|hash| *hash == second.hash);
    let left = rebroadcaster.due_blocks().unwrap();
    assert_eq!(left.heads, [due.heads[2], due.heads[0]]);

    // Nobody is there at all.
    node.pm.peers.unregister(&node.peer.id).unwrap();
    assert_eq!(node.pass(), 0);
    assert_eq!(rebroadcaster.due_blocks().unwrap().heads, left.heads);
}
