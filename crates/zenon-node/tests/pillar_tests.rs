//! What a pillar puts into its momentums, on real chains (go-zenon-v1 `internal/pillar`): the
//! producer's node, and a second one that has seen none of the blocks and imports each momentum.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use tokio::runtime::Runtime;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::MAX_DATA_LENGTH;
use zenon_abi::definition::{
    ABI_COMMON, ABI_PILLARS, ABI_PLASMA, ABI_SPORK, ABI_STAKE, CANCEL_FUSE_METHOD_NAME,
    DELEGATE_METHOD_NAME, DEPOSIT_QSR_METHOD_NAME, FUSE_METHOD_NAME, SPORK_ACTIVATE_METHOD_NAME,
    SPORK_CREATE_METHOD_NAME, STAKE_METHOD_NAME, UPDATE_METHOD_NAME,
};
use zenon_chain::{
    AdmissionWaitPolicy, Chain, ChainError, ChainTestHooks, MomentumEventListener, PriceGrace,
};
use zenon_common::cancel::CancellationToken;
use zenon_common::math::WireInt;
use zenon_common::params::{ProtocolParams, SporkKind, DEFAULT_ACCELERATOR_DURATION};
use zenon_common::task::Task;
use zenon_common::time::{Clock, MockClock};
use zenon_common::types::{
    is_embedded_address, Address, Hash, HashHeight, ImplementedSpork, ACCELERATOR_CONTRACT,
    LIQUIDITY_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD, SENTINEL_CONTRACT,
    SPORK_CONTRACT, STAKE_CONTRACT, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::chain_ticker::ConsensusMomentumStore;
use zenon_consensus::{Consensus, ConsensusError, ConsensusVerifier, PillarReader, ProducerEvent};
use zenon_genesis::mock as g;
use zenon_node::mock::{
    new_mock_zenon_with_genesis, new_mock_zenon_with_params, MockEvent, MockZenon, MockZenonImpl,
    SKIP_VM_CHANGES,
};
use zenon_node::zenon::Zenon;
use zenon_nom::{
    account_block_rlp_length, decode_detailed_momentum, encode_detailed_momentum, AccountBlock,
    AccountBlockTransaction, DetailedMomentum, Momentum, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_p2p::discover::NodeId;
use zenon_p2p::{msg_pipe, Cap, DiscReason, Peer as P2pPeer, RemoteAddr};
use zenon_pillar::content_selector::{worst_case_momentum_header_size, LIST_PREFIX_ALLOWANCE};
use zenon_pillar::{new_pillar_with_supervisor, Manager, PillarManager};
use zenon_pow::dp::MIN_RESOURCE_PRICE;
use zenon_protocol::peer::Peer;
use zenon_protocol::{
    new_broadcaster, new_chain_bridge_with_clock, tokio_now, Broadcaster, BuildMomentum,
    ChainBridgeImpl, ChainManager, InsertAccountBlock, ProtocolManager, SyncInfo, TxPool,
    MAX_DETAILED_MOMENTUM_WIRE_SIZE, PROTOCOL_VERSIONS,
};
use zenon_store::{Patch, WriteOnceStore};
use zenon_testkit::WyRand;
use zenon_vm::verifier::{new_verifier_with_params, MAINNET_CHAIN_IDENTIFIER};
use zenon_vm::{canonical_base_plasma_with_params, new_supervisor_with_params, VmExecError};
use zenon_wallet::KeyPair;

struct Producers(Arc<dyn Consensus>);

impl ConsensusVerifier for Producers {
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        self.0.verify_momentum_producer(momentum)
    }

    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        self.0.verify_momentum_producer_at(frontier, momentum)
    }
}

/// A node that also takes blocks and momentums from others.
struct Node {
    z: Arc<MockZenonImpl>,
    bridge: ChainBridgeImpl,
}

impl Node {
    fn new(params: ProtocolParams) -> Self {
        Self::on(new_mock_zenon_with_params(params))
    }

    fn on(z: Arc<MockZenonImpl>) -> Self {
        let params = z.params();
        let plasma_params = Arc::clone(&params);
        let verifier = new_verifier_with_params(
            z.chain(),
            Some(z.consensus()),
            Arc::new(move |chain, block| {
                let chain = chain.expect("the verifier has a chain");
                canonical_base_plasma_with_params(chain, block, Arc::clone(&plasma_params))
                    .map_err(VmExecError::into_verifier_error)
            }),
            params,
        );
        z.chain()
            .on_halt(|msg, err| panic!("the chain is halted: {msg}: {err:?}"));
        let bridge = new_chain_bridge_with_clock(
            z.chain(),
            Arc::new(Producers(z.consensus())),
            Arc::new(verifier),
            z.supervisor(),
            Arc::new(|msg, err| panic!("the node stops: {msg}: {err:?}")),
            tokio_now(),
        );
        Self { z, bridge }
    }

    /// Imports the chain of `source`, as it comes over the wire: a momentum at a time, or the
    /// whole branch if it replaces one of this node. Returns whether it did.
    fn follow(&self, source: &MockZenonImpl) -> bool {
        let own = frontier(&self.z).height;
        let shared = (1..=own)
            .rev()
            .find(|&height| id_at(&self.z, height) == id_at(source, height))
            .expect("the same genesis");
        let branch: Vec<Arc<DetailedMomentum>> = (shared + 1..=frontier(source).height)
            .map(|height| {
                let wire = encode_detailed_momentum(&momentum_at(source, height)).unwrap();
                assert!(wire.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE);
                Arc::new(decode_detailed_momentum(&wire).unwrap())
            })
            .collect();
        // It is as late here as there.
        self.z.clock().advance_to(source.clock().now());
        let replaces = shared < own;
        let at_once = if replaces { branch.len() } else { 1 };
        for part in branch.chunks(at_once.max(1)) {
            let (index, err) = self.bridge.insert_chain(part);
            assert!(
                err.is_none(),
                "momentum {} is refused: {err:?}",
                part[index].momentum.height
            );
        }
        assert_eq!(frontier(&self.z), frontier(source));
        replaces
    }
}

fn frontier(z: &MockZenonImpl) -> HashHeight {
    z.chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap()
}

fn id_at(z: &MockZenonImpl, height: u64) -> Option<HashHeight> {
    let store = z.chain().get_frontier_momentum_store().unwrap();
    let momentum = store.get_momentum_by_height(height).unwrap();
    momentum.map(|momentum| momentum.identifier())
}

fn momentum_at(z: &MockZenonImpl, height: u64) -> DetailedMomentum {
    let store = z.chain().get_frontier_momentum_store().unwrap();
    let momentum = store.get_momentum_by_height(height).unwrap().unwrap();
    store.prefetch_momentum(&momentum).unwrap()
}

/// The blocks of the next momentum.
fn produce(z: &MockZenonImpl) -> BTreeSet<Hash> {
    z.insert_new_momentum();
    let detailed = momentum_at(z, frontier(z).height);
    detailed.account_blocks.iter().map(|b| b.hash).collect()
}

/// A pending transfer of one ZNN unit that uses `plasma` of the sender's fused plasma.
fn send_with(z: &MockZenonImpl, from: &g::MockKeyPair, plasma: u64) -> AccountBlock {
    z.insert_send_block(
        AccountBlock {
            address: from.address,
            to_address: g::USER2.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(1_i64),
            fused_plasma: plasma,
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    )
    .unwrap()
}

fn spork_call(z: &MockZenonImpl, method: &str, args: &[AbiValue]) -> Hash {
    let call = AccountBlock {
        address: g::SPORK.address,
        to_address: SPORK_CONTRACT,
        data: ABI_SPORK.pack_method(method, args).unwrap(),
        ..AccountBlock::default()
    };
    z.insert_send_block(call, None, SKIP_VM_CHANGES)
        .unwrap()
        .hash
}

/// The first block of the spork address creates a spork, whose ID is the block's hash.
fn create_first_spork(z: &MockZenonImpl) -> Hash {
    let args = ["a-spork".into(), "a description".into()];
    spork_call(z, SPORK_CREATE_METHOD_NAME, &args)
}

/// Parameters under which [`activate_spork`] can activate the spork of `kind`.
fn spork_params(kind: SporkKind) -> ProtocolParams {
    let probe = new_mock_zenon_with_params(ProtocolParams::alphanet());
    let id = create_first_spork(&probe);
    probe.stop_panic();
    ProtocolParams::alphanet().with_spork_override(kind, id)
}

fn dynamic_plasma_params() -> ProtocolParams {
    spork_params(SporkKind::DynamicPlasma)
}

fn activate_dynamic_plasma(z: &MockZenonImpl) {
    assert_eq!(activate_spork(z), z.params().spork_ids.dynamic_plasma);
}

fn activate_spork(z: &MockZenonImpl) -> ImplementedSpork {
    let id = create_first_spork(z);
    let spork = ImplementedSpork { spork_id: id };
    z.insert_new_momentum();
    z.insert_new_momentum();
    spork_call(z, SPORK_ACTIVATE_METHOD_NAME, &[id.into()]);
    for _ in 0..30 {
        z.insert_new_momentum();
        let store = z.chain().get_frontier_momentum_store().unwrap();
        if store.is_spork_active(&spork).unwrap() {
            return spork;
        }
    }
    panic!("the spork is not active");
}

/// Before Dynamic Plasma a momentum has room for a number of blocks, and takes those that have the
/// most plasma for their base plasma, whichever accounts they are from.
#[test]
fn before_dynamic_plasma_the_best_paying_blocks_come_first() {
    let mut params = ProtocolParams::alphanet();
    params.max_account_blocks_in_momentum = 3;
    let z = new_mock_zenon_with_params(params.clone());
    let follower = Node::new(params);
    z.insert_momentums_to(3);

    let base = 21_000;
    let users = [&g::USER1, &g::USER2, &g::USER3, &g::USER4, &g::USER5];
    let first = users.map(|user| send_with(&z, user, base));
    let cheap_parent = &first[0];
    let dear_child = send_with(&z, &g::USER1, 5 * base);
    let mut tied: Vec<&AccountBlock> = first.iter().collect();
    tied.sort_by_key(|block| std::cmp::Reverse(block.hash));

    // The dear block behind a cheap one of its account does not lift it over the others.
    let mut by_price = vec![send_with(&z, &g::PILLAR4, 3 * base).hash];
    for block in tied {
        by_price.push(block.hash);
        if block.hash == cheap_parent.hash {
            by_price.push(dear_child.hash);
        }
    }
    for best in by_price.chunks(3) {
        assert_eq!(produce(&z), best.iter().copied().collect());
    }

    follower.follow(&z);
    z.stop_panic();
    follower.z.stop_panic();
}

/// The selection measures the blocks where go-zenon-v1 estimates. A momentum full to the last byte
/// of that measure still fits a protocol message, and other nodes accept it.
#[test]
fn a_momentum_full_to_the_last_byte_is_accepted() {
    let mut params = dynamic_plasma_params();
    params.default_max_base_plasma_in_momentum = 1_000_000_000;
    params.default_fused_plasma_target = 1_000_000_000;
    params.default_pow_plasma_target = 1_000_000_000;
    params.max_uncommitted_blocks_per_account = 1_000;
    let z = new_mock_zenon_with_params(params.clone());
    let follower = Node::new(params);
    activate_dynamic_plasma(&z);
    z.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: PLASMA_CONTRACT,
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from(400_000 * g::ZEXP),
            data: ABI_PLASMA
                .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::SPORK.address)])
                .unwrap(),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    for _ in 0..3 {
        z.insert_new_momentum();
    }
    follower.follow(&z);

    // Pays a little more than the least, so that this account goes first.
    let send_data = |len: usize| {
        z.insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: g::USER2.address,
                data: vec![7; len],
                fused_plasma: 21_000 + 68 * len as u64 + 1_000,
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap()
    };
    let cost = |block: &AccountBlock| {
        account_block_rlp_length(block).unwrap() + block.header().rlp_encoded_len()
    };
    let mut room =
        MAX_DETAILED_MOMENTUM_WIRE_SIZE - worst_case_momentum_header_size() - LIST_PREFIX_ALLOWANCE;
    let mut blocks = Vec::new();
    let full = loop {
        let block = send_data(MAX_DATA_LENGTH);
        let cost = cost(&block);
        room -= cost;
        blocks.push(block.hash);
        if room < 2 * cost {
            break cost;
        }
    };
    for of in [room / 2, room - room / 2] {
        let block = send_data(MAX_DATA_LENGTH + of - full);
        assert_eq!(cost(&block), of);
        room -= of;
        blocks.push(block.hash);
    }
    assert_eq!(room, 0);
    let without_room = send_with(&z, &g::USER1, 21_000);

    assert_eq!(produce(&z), blocks.into_iter().collect());
    let detailed = momentum_at(&z, frontier(&z).height);
    let wire = encode_detailed_momentum(&detailed).unwrap().len();
    assert!(wire > MAX_DETAILED_MOMENTUM_WIRE_SIZE - 200, "{wire} bytes");
    assert_eq!(produce(&z), BTreeSet::from([without_room.hash]));

    follower.follow(&z);
    z.stop_panic();
    follower.z.stop_panic();
}

/// On mainnet an account may receive what was sent to another one, up to a height that counts for
/// the momentum before (`verifier.receiverMismatchTolerated`). Such a receive can still be pending
/// after it, and is left out then, with the account's blocks above it.
#[test]
fn a_pending_receive_that_the_next_momentum_may_not_have_is_left_out() {
    let mut params = ProtocolParams::alphanet();
    params.receiver_mismatch_enforcement_height = 4;
    let mut mainnet = g::EMBEDDED_GENESIS.clone();
    mainnet.chain_identifier = MAINNET_CHAIN_IDENTIFIER;
    let [producer, other] =
        [(); 2].map(|()| Node::on(new_mock_zenon_with_genesis(&mainnet, params.clone())));
    let send = send_with(&producer.z, &g::USER1, 21_000);
    producer.z.insert_momentums_to(3);
    other.follow(&producer.z);

    let by_another = AccountBlock {
        address: g::USER3.address,
        ..AccountBlock::default()
    };
    let receive = producer
        .z
        .insert_receive_block(send.header(), Some(by_another), None, SKIP_VM_CHANGES)
        .unwrap();
    let above_it = send_with(&producer.z, &g::USER3, 21_000);
    let valid = send_with(&producer.z, &g::USER1, 21_000);
    other.z.insert_new_momentum();
    producer.follow(&other.z);
    let pending = producer
        .z
        .chain()
        .get_uncommitted_account_blocks_by_address(g::USER3.address);
    assert_eq!(pending, [receive, above_it]);

    assert_eq!(produce(&producer.z), BTreeSet::from([valid.hash]));
    other.follow(&producer.z);
    for node in [producer, other] {
        node.z.stop_panic();
    }
}

/// The pool keeps what it can't check after a rollback, because a read failed. Such a block may
/// stand on one that is no longer confirmed, or acknowledge a momentum that is gone.
#[test]
fn what_a_rollback_left_in_the_pool_is_left_out() {
    let [producer, other] = [(); 2].map(|()| Node::new(ProtocolParams::alphanet()));
    producer.z.insert_momentums_to(3);
    other.follow(&producer.z);
    let shared = frontier(&producer.z);
    send_with(&producer.z, &g::USER1, 21_000);
    producer.z.insert_new_momentum();
    let left = [(&g::USER1, shared), (&g::USER3, frontier(&producer.z))].map(
        |(user, momentum_acknowledged)| {
            let block = AccountBlock {
                address: user.address,
                to_address: g::USER2.address,
                momentum_acknowledged,
                ..AccountBlock::default()
            };
            let made = producer.z.insert_send_block(block, None, SKIP_VM_CHANGES);
            made.unwrap().hash
        },
    );

    let chain = producer.z.chain();
    let accounts = [g::USER1.address, g::USER3.address];
    let insert = chain.acquire_insert("before the reorg");
    let pool = chain.snapshot_uncommitted(&insert, &accounts);
    drop(insert);
    for _ in 0..2 {
        other.z.insert_new_momentum();
    }
    assert!(producer.follow(&other.z));
    let insert = chain.acquire_insert("as if it could not be checked");
    chain.restore_uncommitted(&insert, Some(pool)).unwrap();
    drop(insert);
    let pending = chain.get_all_uncommitted_account_blocks();
    let pending = pending.iter().map(|block| block.hash);
    assert_eq!(pending.collect::<BTreeSet<_>>(), left.into());

    let valid = send_with(&producer.z, &g::USER2, 21_000);
    assert_eq!(produce(&producer.z), BTreeSet::from([valid.hash]));
    other.follow(&producer.z);
    for node in [producer, other] {
        node.z.stop_panic();
    }
}

/// What the search below has seen, over all its chains.
#[derive(Debug, Default)]
struct Seen {
    blocks: usize,
    contract_receives: usize,
    reorgs: usize,
    pending_after_reorg: usize,
    dynamic_plasma: usize,
    prices_above_the_least: usize,
}

/// Blocks of random users, on two nodes that produce apart from each other every now and then.
struct Search {
    rng: WyRand,
    producers: [Node; 2],
    observer: Node,
    sends: Vec<AccountBlock>,
    spork: Hash,
    seen: Seen,
}

impl Search {
    fn new(seed: u64, params: &ProtocolParams) -> Self {
        let [a, b, observer] = [(); 3].map(|()| Node::new(params.clone()));
        let spork = create_first_spork(&a.z);
        for _ in 0..3 {
            a.z.insert_new_momentum();
        }
        b.follow(&a.z);
        Self {
            rng: WyRand::new(seed),
            producers: [a, b],
            observer,
            sends: Vec::new(),
            spork,
            seen: Seen::default(),
        }
    }

    fn below(&mut self, n: usize) -> usize {
        self.rng.range_u64(0, n as u64 - 1) as usize
    }

    fn user(&mut self) -> &'static g::MockKeyPair {
        let users = [
            &g::USER1,
            &g::USER2,
            &g::USER3,
            &g::USER4,
            &g::USER5,
            &g::PILLAR4,
            &g::PILLAR5,
        ];
        users[self.below(users.len())]
    }

    /// A block as a wallet may make it, valid or not.
    fn template(&mut self, z: &MockZenonImpl) -> (AccountBlock, &'static g::MockKeyPair) {
        let to = self.user().address;
        let amount = self.rng.range_u64(1, 20) as i64;
        let send = |to_address, token_standard, amount: i64, data| AccountBlock {
            block_type: BLOCK_TYPE_USER_SEND,
            to_address,
            token_standard,
            amount: WireInt::from(amount),
            data,
            ..AccountBlock::default()
        };
        let (znn, qsr) = (ZNN_TOKEN_STANDARD, QSR_TOKEN_STANDARD);
        let (mut block, user) = match self.below(10) {
            0..=3 => (send(to, znn, amount, vec![]), self.user()),
            4..=6 if !self.sends.is_empty() => {
                let index = self.below(self.sends.len());
                let from = self.sends[index].clone();
                let users = [&*g::USER1, &g::USER2, &g::USER3, &g::USER4, &g::USER5];
                let pillars = [&*g::PILLAR4, &g::PILLAR5];
                let user = users.into_iter().chain(pillars);
                let user = user
                    .into_iter()
                    .find(|user| user.address == from.to_address);
                let receive = AccountBlock {
                    block_type: BLOCK_TYPE_USER_RECEIVE,
                    from_block_hash: from.hash,
                    ..AccountBlock::default()
                };
                (receive, user.expect("only sends to users are listed"))
            }
            7 => {
                let args = [AbiValue::Address(to)];
                let data = ABI_PLASMA.pack_method(FUSE_METHOD_NAME, &args).unwrap();
                (send(PLASMA_CONTRACT, qsr, 10 * g::ZEXP, data), self.user())
            }
            8 => {
                let args = [AbiValue::from(30_i64 * 24 * 3600)];
                let data = ABI_STAKE.pack_method(STAKE_METHOD_NAME, &args).unwrap();
                (send(STAKE_CONTRACT, znn, g::ZEXP, data), self.user())
            }
            9 => {
                let args = [AbiValue::from(g::PILLAR1_NAME)];
                let data = ABI_PILLARS
                    .pack_method(DELEGATE_METHOD_NAME, &args)
                    .unwrap();
                (send(PILLAR_CONTRACT, znn, 0, data), self.user())
            }
            // Refunded by a send of the contract.
            _ => (
                send(TOKEN_CONTRACT, znn, amount, vec![1, 2, 3, 4]),
                self.user(),
            ),
        };
        block.address = user.address;
        // An older momentum than the last one, and more plasma than needed.
        let height = frontier(z).height;
        let back = self.rng.range_u64(0, 6).saturating_sub(3).min(height - 1);
        block.momentum_acknowledged = id_at(z, height - back).unwrap();
        if self.below(3) == 0 {
            block.fused_plasma = 21_000 * self.rng.range_u64(3, 9);
        }
        (block, user)
    }

    /// Makes a block on one node and sends it to the other one, or not.
    fn user_block(&mut self, on: usize) {
        let z = Arc::clone(&self.producers[on].z);
        let (mut template, user) = self.template(&z);
        let signer =
            |data: &[u8]| Ok((user.sign(data).to_vec(), user.address, user.public.to_vec()));
        let made = z
            .supervisor()
            .generate_from_template(&mut template, Some(&signer));
        let Ok(transaction) = made else { return };
        self.publish(on, transaction);
    }

    fn publish(&mut self, on: usize, transaction: AccountBlockTransaction) {
        let block = transaction.block.clone();
        let chain = self.producers[on].z.chain();
        let insert = chain.acquire_insert("a user's block");
        let added = chain.add_account_block_transaction(&insert, transaction);
        drop(insert);
        if added.is_err() {
            return;
        }
        if block.block_type == BLOCK_TYPE_USER_SEND && !is_embedded_address(block.to_address) {
            self.sends.push(block.clone());
        }
        if self.rng.next_bool() {
            let _ = self.producers[1 - on]
                .bridge
                .add_account_blocks(&[block], &CancellationToken::new());
        }
    }

    fn produce(&mut self, on: usize) {
        for _ in 0..self.below(5) {
            self.user_block(on);
        }
        let z = &self.producers[on].z;
        z.insert_new_momentum();
        let DetailedMomentum {
            momentum,
            account_blocks: blocks,
        } = momentum_at(z, frontier(z).height);
        self.seen.prices_above_the_least +=
            usize::from(momentum.next_fusion_price > MIN_RESOURCE_PRICE);
        self.seen.blocks += blocks.len();
        self.seen.contract_receives += blocks
            .iter()
            .filter(|block| block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE)
            .count();
    }

    /// Every momentum either producer makes is valid for a node that has none of the blocks.
    fn observe(&mut self, on: usize) {
        self.observer.follow(&self.producers[on].z);
        let pending = self.observer.z.chain().get_all_uncommitted_account_blocks();
        assert_eq!(pending, []);
    }

    fn round(&mut self) {
        let shorter = self.below(2);
        let length = self.below(4);
        for _ in 0..length {
            self.produce(shorter);
        }
        self.observe(shorter);
        // The other producer has not seen them, and makes the longer branch.
        for _ in 0..=length {
            self.produce(1 - shorter);
        }
        self.observe(1 - shorter);
        for _ in 0..self.below(6) {
            self.user_block(shorter);
        }
        let [a, b] = &self.producers;
        let (loser, winner) = if shorter == 0 { (a, b) } else { (b, a) };
        if loser.follow(&winner.z) {
            self.seen.reorgs += 1;
            let pending = loser.z.chain().get_all_uncommitted_account_blocks();
            self.seen.pending_after_reorg += pending.len();
        }
    }

    /// Again, if a reorg has taken the last call away.
    fn activate_dynamic_plasma(&self) {
        let z = &self.producers[0].z;
        let store = z.chain().get_frontier_momentum_store().unwrap();
        let sporks = store.get_all_defined_sporks().unwrap();
        if sporks.iter().any(|spork| !spork.activated) {
            spork_call(z, SPORK_ACTIVATE_METHOD_NAME, &[self.spork.into()]);
        }
    }

    fn run(mut self, rounds: usize) -> Seen {
        let activation = self.below(rounds / 2);
        for round in 0..rounds {
            if round >= activation {
                self.activate_dynamic_plasma();
            }
            self.round();
        }
        let store = self
            .observer
            .z
            .chain()
            .get_frontier_momentum_store()
            .unwrap();
        let spork = self.observer.z.params().spork_ids.dynamic_plasma;
        self.seen.dynamic_plasma += usize::from(store.is_spork_active(&spork).unwrap());
        for node in self.producers.iter().chain([&self.observer]) {
            node.z.stop_panic();
        }
        self.seen
    }
}

/// Whatever is pending, no momentum is made that another node refuses.
///
/// `ZENON_PROP_SEED` starts the search somewhere else.
#[test]
fn a_node_without_the_blocks_accepts_every_momentum_that_is_made() {
    // Little room, so that blocks wait for several momentums, and prices that move at once.
    let mut params = dynamic_plasma_params();
    params.max_account_blocks_in_momentum = 4;
    params.default_max_base_plasma_in_momentum = 210_000;
    params.default_fused_plasma_target = 42_000;
    params.default_max_price_change_percent = 50;
    params.default_price_change_denominator = 1;
    let mut seeds = WyRand::new(WyRand::seed_from_env());
    let mut seen = Seen::default();
    for _ in 0..4 {
        let one = Search::new(seeds.next_u64(), &params).run(12);
        seen.blocks += one.blocks;
        seen.contract_receives += one.contract_receives;
        seen.reorgs += one.reorgs;
        seen.pending_after_reorg += one.pending_after_reorg;
        seen.dynamic_plasma += one.dynamic_plasma;
        seen.prices_above_the_least += one.prices_above_the_least;
    }
    println!("{seen:?}");
    assert!(seen.blocks > 100 && seen.contract_receives > 20, "{seen:?}");
    assert!(seen.reorgs > 10 && seen.pending_after_reorg > 0, "{seen:?}");
    assert!(
        seen.dynamic_plasma > 0 && seen.prices_above_the_least > 10,
        "{seen:?}"
    );
}

type OnUpdateCheck = Box<dyn Fn(usize) + Send + Sync>;
type OnBuild = Box<dyn Fn() + Send + Sync>;
type OnSlot = Box<dyn Fn(&ProducerEvent) + Send + Sync>;

/// The consensus of a pillar. It tells when the pillar looks whether a contract is due for an
/// `Update`, and when it verifies the momentum that it has just built, and counts how often it asks
/// whose slot it is.
struct WatchedConsensus {
    inner: Arc<dyn Consensus>,
    asked: AtomicUsize,
    on_slot: Mutex<Option<OnSlot>>,
    checks: AtomicUsize,
    on_update_check: Mutex<Option<OnUpdateCheck>>,
    builds: AtomicUsize,
    on_build: Mutex<Option<OnBuild>>,
}

impl ConsensusVerifier for WatchedConsensus {
    fn verify_momentum_producer(&self, momentum: &Momentum) -> Result<bool, ConsensusError> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        if let Some(on_build) = &*self.on_build.lock().unwrap() {
            on_build();
        }
        self.inner.verify_momentum_producer(momentum)
    }

    fn verify_momentum_producer_at(
        &self,
        frontier: HashHeight,
        momentum: &Momentum,
    ) -> Result<bool, ConsensusError> {
        self.inner.verify_momentum_producer_at(frontier, momentum)
    }
}

impl Consensus for WatchedConsensus {
    fn init(&self) -> Result<(), ConsensusError> {
        self.inner.init()
    }

    fn start(&self) -> Result<(), ConsensusError> {
        self.inner.start()
    }

    fn stop(&self) -> Result<(), ConsensusError> {
        self.inner.stop()
    }

    fn get_momentum_producer(&self, timestamp: SystemTime) -> Result<Address, ConsensusError> {
        self.inner.get_momentum_producer(timestamp)
    }

    fn slot_at(&self, time: SystemTime) -> Result<Option<ProducerEvent>, ConsensusError> {
        let slot = self.inner.slot_at(time);
        if let (Ok(Some(slot)), Some(on_slot)) = (&slot, &*self.on_slot.lock().unwrap()) {
            on_slot(slot);
        }
        self.asked.fetch_add(1, Ordering::SeqCst);
        slot
    }

    fn frontier_pillar_reader(&self) -> Arc<dyn PillarReader> {
        self.inner.frontier_pillar_reader()
    }

    fn fixed_pillar_reader(&self, identifier: HashHeight) -> Arc<dyn PillarReader> {
        self.inner.fixed_pillar_reader(identifier)
    }

    fn fixed_pillar_reader_for_store(
        &self,
        momentum_store: Option<Arc<dyn ConsensusMomentumStore>>,
    ) -> Arc<dyn PillarReader> {
        let check = self.checks.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(on_update_check) = &*self.on_update_check.lock().unwrap() {
            on_update_check(check);
        }
        self.inner.fixed_pillar_reader_for_store(momentum_store)
    }
}

/// The mock's broadcaster. It keeps the last momentum as the pillar built it, which is what goes to
/// other nodes, and may not be ready to produce.
struct Network {
    inner: Arc<dyn Broadcaster>,
    ready: AtomicBool,
    built: Mutex<Option<DetailedMomentum>>,
    /// Told when the pillar is about to take the insert lock for its momentum.
    on_create: Mutex<Option<mpsc::Sender<()>>>,
}

impl Broadcaster for Network {
    fn sync_info(&self) -> SyncInfo {
        self.inner.sync_info()
    }

    fn ready_to_produce(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    fn create_momentum(&self, build: &BuildMomentum<'_>) {
        if let Some(on_create) = &*self.on_create.lock().unwrap() {
            on_create.send(()).unwrap();
        }
        self.inner.create_momentum(&|insert| {
            let built = build(insert);
            let detailed = built.as_ref().map(|(_, detailed)| detailed.clone());
            *self.built.lock().unwrap() = detailed;
            built
        });
    }

    fn create_account_block(
        &self,
        transaction: AccountBlockTransaction,
        insert: &InsertAccountBlock<'_>,
    ) -> Result<(), ChainError> {
        self.inner.create_account_block(transaction, insert)
    }
}

/// One pillar that makes the momentums of all producers, so that its slots follow each other.
struct Pillar {
    z: Arc<MockZenonImpl>,
    /// Stands at the start of the slot, unless a test moves it.
    clock: Arc<MockClock>,
    network: Arc<Network>,
    consensus: Arc<WatchedConsensus>,
    manager: Arc<PillarManager>,
    runtime: Runtime,
}

impl Pillar {
    fn new(params: ProtocolParams) -> Self {
        Self::on(new_mock_zenon_with_params(params))
    }

    fn on(z: Arc<MockZenonImpl>) -> Self {
        let broadcaster = z.broadcaster();
        Self::with_broadcaster(z, broadcaster)
    }

    fn with_broadcaster(z: Arc<MockZenonImpl>, broadcaster: Arc<dyn Broadcaster>) -> Self {
        let consensus = Arc::new(WatchedConsensus {
            inner: z.consensus(),
            asked: AtomicUsize::new(0),
            on_slot: Mutex::new(None),
            checks: AtomicUsize::new(0),
            on_update_check: Mutex::new(None),
            builds: AtomicUsize::new(0),
            on_build: Mutex::new(None),
        });
        let supervisor = new_supervisor_with_params(
            Some(z.chain()),
            Some(Arc::clone(&consensus) as Arc<dyn Consensus>),
            z.params(),
        );
        let network = Arc::new(Network {
            inner: broadcaster,
            ready: AtomicBool::new(true),
            built: Mutex::new(None),
            on_create: Mutex::new(None),
        });
        let clock = Arc::new(MockClock::from_unix(0));
        let mut params = (*z.params()).clone();
        params.clock = Arc::clone(&clock) as Arc<dyn Clock>;
        let manager = new_pillar_with_supervisor(
            z.chain(),
            Arc::clone(&consensus) as Arc<dyn Consensus>,
            Arc::clone(&network) as Arc<dyn Broadcaster>,
            Arc::new(supervisor),
            Arc::new(params),
        );
        let runtime = Runtime::new().unwrap();
        Self {
            z,
            clock,
            network,
            consensus,
            manager,
            runtime,
        }
    }

    /// Calls `listener` after every execution of a contract receive, with how many there were.
    fn on_execution(&self, listener: impl Fn(usize) + Send + Sync + 'static) {
        let executions = AtomicUsize::new(0);
        self.manager
            .set_receipt_listener(Some(Arc::new(move |_, _| {
                listener(executions.fetch_add(1, Ordering::SeqCst) + 1);
            })));
    }

    /// Calls `on_update_check` when a slot looks whether the first, second, ... contract is due.
    fn on_update_check(&self, on_update_check: impl Fn(usize) + Send + Sync + 'static) {
        *self.consensus.on_update_check.lock().unwrap() = Some(Box::new(on_update_check));
    }

    /// Calls `on_build` when a slot has built its momentum, which is not in the chain yet.
    fn on_build(&self, on_build: impl Fn() + Send + Sync + 'static) {
        *self.consensus.on_build.lock().unwrap() = Some(Box::new(on_build));
    }

    fn on_slot(&self, on_slot: impl Fn(&ProducerEvent) + Send + Sync + 'static) {
        *self.consensus.on_slot.lock().unwrap() = Some(Box::new(on_slot));
    }

    fn use_key_of(&self, producer: Address) {
        let key = g::PILLAR_KEYS.iter().find(|key| key.address == producer);
        let key = KeyPair::from_seed(key.unwrap().seed());
        self.manager.set_coin_base(Some(Arc::new(key)));
    }

    /// Sets the clocks of the pillar and its node.
    fn set_time(&self, time: SystemTime) {
        self.clock.set(time);
        self.z.clock().advance_to(time);
    }

    /// Starts the pillar of `producer`, which runs its slots itself then.
    fn start(&self, producer: Address) {
        self.use_key_of(producer);
        self.runtime
            .block_on(async { self.manager.start() })
            .expect("the pillar starts");
    }

    /// Waits until the pillar has done all that it does at this time, on this chain.
    fn settle(&self) {
        let asked = self.consensus.asked.load(Ordering::SeqCst);
        let height = frontier(&self.z).height;
        // The first answer can be about the time before, and the third one comes after the slot
        // that the second one may have begun.
        wait_until(|| {
            self.consensus.asked.load(Ordering::SeqCst) >= asked + 3
                || frontier(&self.z).height > height
        });
    }

    fn next_slot(&self) -> (SystemTime, Address) {
        let store = self.z.chain().get_frontier_momentum_store().unwrap();
        let previous = store.get_frontier_momentum().unwrap().unwrap();
        let start_time = previous.timestamp_time() + Duration::from_secs(10);
        let producer = self.consensus.get_momentum_producer(start_time);
        (start_time, producer.unwrap())
    }

    fn start_slot(&self) -> Arc<Task> {
        self.start_slot_after(Duration::ZERO, Duration::from_secs(10))
    }

    /// Starts the next slot, of the given length, with `delay`.
    fn start_slot_after(&self, delay: Duration, length: Duration) -> Arc<Task> {
        self.consensus.checks.store(0, Ordering::SeqCst);
        let (start_time, producer) = self.next_slot();
        self.clock.set(start_time + delay);
        self.use_key_of(producer);
        let event = ProducerEvent {
            start_time,
            end_time: start_time + length,
            producer,
            name: String::new(),
        };
        self.runtime
            .block_on(self.manager.process(event))
            .expect("the pillar runs")
    }

    /// The contract receives of the next slot, in their order.
    fn slot(&self) -> Vec<Address> {
        self.z.clear_events();
        self.start_slot().wait_blocking();
        self.receives()
    }

    /// The contract receives of the next slot that makes any.
    fn slot_with_receives(&self) -> Vec<Address> {
        let mut slots = (0..3).map(|_| self.slot());
        slots
            .find(|receives| !receives.is_empty())
            .expect("contract receives")
    }

    /// How many blocks each momentum of the last slot has.
    fn momentums(&self) -> Vec<usize> {
        let events = self.z.events();
        let momentums = events.into_iter().filter_map(|event| match event {
            MockEvent::MomentumInserted { blocks, .. } => Some(blocks),
            _ => None,
        });
        momentums.collect()
    }

    fn receives(&self) -> Vec<Address> {
        let events = self.z.events();
        let receives = events.into_iter().filter_map(|event| match event {
            MockEvent::AccountBlockInserted {
                header,
                block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
                ..
            } => Some(header.address),
            _ => None,
        });
        receives.collect()
    }

    /// The contracts that the last slot has called to update them.
    fn updates(&self) -> Vec<Address> {
        let update = ABI_COMMON.pack_method(UPDATE_METHOD_NAME, &[]).unwrap();
        let events = self.z.events();
        let updates = events.into_iter().filter_map(|event| match event {
            MockEvent::AccountBlockInserted {
                to_address, data, ..
            } if data == update => Some(to_address),
            _ => None,
        });
        updates.collect()
    }

    /// The pending updates of the last slot's producer.
    fn pending_updates(&self) -> Vec<AccountBlock> {
        let update = ABI_COMMON.pack_method(UPDATE_METHOD_NAME, &[]).unwrap();
        let producer = self.manager.get_coin_base().unwrap();
        let chain = self.z.chain();
        let mut pending = chain.get_uncommitted_account_blocks_by_address(producer);
        pending.retain(|block| block.data == update);
        pending
    }

    /// The updates of the next slot that makes any.
    fn slot_with_updates(&self) -> Vec<Address> {
        let mut slots = (0..5).map(|_| {
            self.slot();
            self.updates()
        });
        slots.find(|updates| !updates.is_empty()).expect("updates")
    }

    /// A call that `contract` receives without an error.
    fn call(&self, from: &g::MockKeyPair, contract: Address) -> AccountBlock {
        let data = if contract == PLASMA_CONTRACT {
            ABI_PLASMA.pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(from.address)])
        } else {
            ABI_COMMON.pack_method(DEPOSIT_QSR_METHOD_NAME, &[])
        };
        let call = AccountBlock {
            address: from.address,
            to_address: contract,
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from(10 * g::ZEXP),
            data: data.unwrap(),
            ..AccountBlock::default()
        };
        self.z
            .insert_send_block(call, None, SKIP_VM_CHANGES)
            .unwrap()
    }
}

impl Drop for Pillar {
    fn drop(&mut self) {
        self.runtime.block_on(self.manager.stop()).unwrap();
        self.z.stop_panic();
    }
}

/// Opens and closes a reorg window.
fn pass_through_a_reorg(chain: &Chain) {
    let insert = chain.acquire_insert("reorg");
    let frontier = chain
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();
    chain.rollback_to(&insert, frontier).unwrap();
}

/// Port of `TestAutoReceiver_RoundRobinAcrossEmbeddedContracts`: every contract receives one block
/// in turn. A slot ends after 80 of them, and the next one goes on where it ended.
#[test]
fn contracts_receive_in_turns_and_a_slot_has_room_for_80_receives() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    let contracts = [PLASMA_CONTRACT, PILLAR_CONTRACT, SENTINEL_CONTRACT];
    let users = [&*g::USER1, &g::USER2, &g::USER3, &g::USER4];
    for user in users {
        for contract in contracts {
            for _ in 0..7 {
                pillar.call(user, contract);
            }
        }
    }

    let turns = contracts.iter().copied().cycle();
    let first = pillar.slot_with_receives();
    assert_eq!(first, turns.take(80).collect::<Vec<_>>());
    // Of 28 each, the first two contracts have received 27, and the third one 26.
    assert_eq!(
        pillar.slot_with_receives(),
        [
            SENTINEL_CONTRACT,
            PLASMA_CONTRACT,
            PILLAR_CONTRACT,
            SENTINEL_CONTRACT
        ]
    );
    assert_eq!(pillar.slot(), []);

    let store = pillar.z.chain().get_frontier_momentum_store().unwrap();
    let plasma = store.account_store(PLASMA_CONTRACT);
    assert_eq!(plasma.sequencer_front_index().unwrap(), 28);
}

/// A contract that fails is tried again in its next turn.
#[test]
fn a_contract_that_failed_gets_its_next_turn() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    let chain = pillar.z.chain();
    let hooks = ChainTestHooks::new();
    chain.set_test_hooks(Arc::clone(&hooks));
    for contract in [PLASMA_CONTRACT, PILLAR_CONTRACT] {
        pillar.call(&g::USER1, contract);
    }

    let plasma = chain.get_frontier_account_store(PLASMA_CONTRACT);
    hooks.set_panic_account_store_at(Some(plasma.identifier().unwrap()));
    pillar.on_execution(move |_| hooks.set_panic_account_store_at(None));
    assert_eq!(
        pillar.slot_with_receives(),
        [PILLAR_CONTRACT, PLASMA_CONTRACT]
    );
}

/// A receive is executed and inserted without a reorg in between, or executed again.
#[test]
fn a_receive_that_a_reorg_overlapped_is_made_again() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    for contract in [PLASMA_CONTRACT, PILLAR_CONTRACT] {
        pillar.call(&g::USER1, contract);
    }
    let executions = Arc::new(AtomicUsize::new(0));
    let (chain, seen) = (pillar.z.chain(), Arc::clone(&executions));
    pillar.on_execution(move |execution| {
        seen.store(execution, Ordering::SeqCst);
        if execution == 1 {
            pass_through_a_reorg(&chain);
        }
    });
    assert_eq!(
        pillar.slot_with_receives(),
        [PLASMA_CONTRACT, PILLAR_CONTRACT]
    );
    assert_eq!(executions.load(Ordering::SeqCst), 3);
}

/// Port of `TestAutoReceiver_ReorgFenceReturnsPartialPassWithError`: a reorg that does not end, or
/// that leaves the chain in an unknown state, is no contract's fault, and ends the pass.
#[test]
fn a_reorg_in_the_way_ends_the_receives_of_the_slot() {
    for halt in [false, true] {
        let pillar = Pillar::new(ProtocolParams::alphanet());
        for contract in [PLASMA_CONTRACT, PILLAR_CONTRACT, SENTINEL_CONTRACT] {
            pillar.call(&g::USER1, contract);
        }
        let executions = Arc::new(AtomicUsize::new(0));
        let (chain, seen) = (pillar.z.chain(), Arc::clone(&executions));
        pillar.on_execution(move |execution| {
            seen.store(execution, Ordering::SeqCst);
            if halt && execution == 2 {
                let insert = chain.acquire_insert("failed reorg");
                chain.halt(
                    &insert,
                    &ChainError::Other("injected restore failure".into()),
                );
            } else if (2..=5).contains(&execution) {
                pass_through_a_reorg(&chain);
            }
        });
        assert_eq!(pillar.slot_with_receives(), [PLASMA_CONTRACT]);
        let expected = if halt { 2 } else { 5 };
        assert_eq!(executions.load(Ordering::SeqCst), expected);
        if !halt {
            // The turn of the contract that was not to blame is over.
            assert_eq!(pillar.slot(), [SENTINEL_CONTRACT, PILLAR_CONTRACT]);
        }
    }
}

/// The end of a slot also ends its wait for a reorg.
#[test]
fn a_slot_that_ends_does_not_wait_for_a_reorg() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    pillar.call(&g::USER1, PLASMA_CONTRACT);
    pillar.z.insert_new_momentum();
    let chain = pillar.z.chain();
    let (open, opened) = (Barrier::new(2), Barrier::new(2));
    let (open, opened) = (Arc::new(open), Arc::new(opened));
    let (close, closed) = mpsc::channel::<()>();
    let reorg = {
        let (chain, open, opened) = (Arc::clone(&chain), Arc::clone(&open), Arc::clone(&opened));
        thread::spawn(move || {
            open.wait();
            let insert = chain.acquire_insert("reorg");
            let frontier = chain
                .get_frontier_momentum_store()
                .unwrap()
                .identifier()
                .unwrap();
            chain.rollback_to(&insert, frontier).unwrap();
            opened.wait();
            let _ = closed.recv();
        })
    };
    pillar.on_execution(move |_| {
        open.wait();
        opened.wait();
    });
    let slot = pillar.start_slot();
    let started = Instant::now();
    while chain.account_pool().admissions_waiting_on_reorg() == 0 {
        let gone = slot.is_finished() || started.elapsed() > Duration::from_secs(10);
        assert!(!gone, "nothing waits for the reorg");
        thread::yield_now();
    }
    slot.force_stop();
    let stopped = Instant::now();
    slot.wait_blocking();
    assert!(stopped.elapsed() < Duration::from_secs(4), "it waited on");
    assert_eq!(pillar.receives(), []);
    drop(close);
    reorg.join().unwrap();
}

/// A contract whose `Update` fails keeps no other from its own, and gets it in the next slot.
#[test]
fn an_update_that_fails_does_not_end_the_run() {
    let pillar = Pillar::new(ProtocolParams::alphanet().with_update_min_num_momentums(2));
    let chain = pillar.z.chain();
    let hooks = ChainTestHooks::new();
    chain.set_test_hooks(Arc::clone(&hooks));
    let (manager, disarm) = (Arc::downgrade(&pillar.manager), Arc::clone(&hooks));
    pillar.on_update_check(move |check| {
        let producer = manager.upgrade().unwrap().get_coin_base().unwrap();
        let frontier = chain.get_frontier_account_store(producer).identifier();
        let first = (check == 1).then(|| frontier.unwrap());
        hooks.set_panic_account_store_at(first);
    });
    assert_eq!(
        pillar.slot_with_updates(),
        [STAKE_CONTRACT, SENTINEL_CONTRACT, LIQUIDITY_CONTRACT]
    );
    pillar.on_update_check(|_| ());
    disarm.set_panic_account_store_at(None);
    assert_eq!(pillar.slot_with_updates(), [PILLAR_CONTRACT]);
}

/// A run of updates decides on one state of the chain. A reorg ends it, and the next slot makes
/// the rest (`TestContractUpdater_ReorgWindowDuringRunIsNotReportedComplete`).
#[test]
fn a_reorg_ends_the_updates_of_the_slot() {
    let pillar = Pillar::new(ProtocolParams::alphanet().with_update_min_num_momentums(2));
    let chain = pillar.z.chain();
    pillar.on_update_check(move |check| {
        if check == 2 {
            pass_through_a_reorg(&chain);
        }
    });
    assert_eq!(pillar.slot_with_updates(), [PILLAR_CONTRACT]);
    assert_eq!(pillar.consensus.checks.load(Ordering::SeqCst), 2);
    pillar.on_update_check(|_| ());
    assert_eq!(
        pillar.slot_with_updates(),
        [STAKE_CONTRACT, SENTINEL_CONTRACT, LIQUIDITY_CONTRACT]
    );
}

/// A producer has one `Update` of each contract pending at most, also before Dynamic Plasma.
#[test]
fn a_pending_update_is_not_made_again() {
    let mut params = ProtocolParams::alphanet().with_update_min_num_momentums(2);
    params.max_account_blocks_in_momentum = 1;
    let pillar = Pillar::new(params);
    for _ in 0..8 {
        // Takes the one place in the momentum.
        send_with(&pillar.z, &g::USER1, 5 * 21_000);
        pillar.slot();
    }
    let pending = pillar.z.chain().get_all_uncommitted_account_blocks();
    let calls: Vec<_> = pending
        .iter()
        .filter(|block| is_embedded_address(block.to_address))
        .map(|block| (block.address, block.to_address))
        .collect();
    assert!(calls.len() >= 4, "{calls:?}");
    let once: BTreeSet<_> = calls.iter().copied().collect();
    assert_eq!(calls.len(), once.len(), "{calls:?}");
}

/// The producer's own blocks have to pay the price of the frontier. The price of the momentum
/// before is only good enough for blocks of others, which were on their way.
#[test]
fn an_update_below_the_price_of_the_frontier_is_refused() {
    let mut params = dynamic_plasma_params().with_update_min_num_momentums(30);
    params.default_max_base_plasma_in_momentum = 210_000;
    params.default_fused_plasma_target = 42_000;
    params.default_max_price_change_percent = 250;
    params.default_price_change_denominator = 1;
    let own = Arc::new(Node::new(params.clone()));
    // Makes no updates itself.
    let other = Node::new(params.with_update_min_num_momentums(1_000));
    activate_dynamic_plasma(&own.z);
    own.z.insert_momentums_to(29);

    let pillar = Pillar::on(Arc::clone(&own.z));
    let raised = Arc::new(AtomicUsize::new(0));
    let (node, prices) = (Arc::clone(&own), Arc::clone(&raised));
    pillar.on_update_check(move |check| {
        if check > 1 || frontier(&node.z).height < 30 {
            return;
        }
        other.follow(&node.z);
        for user in [&g::USER1, &g::USER2, &g::USER3, &g::USER4, &g::USER5] {
            send_with(&other.z, user, 21_000);
            send_with(&other.z, user, 21_000);
        }
        other.z.insert_new_momentum();
        assert!(!node.follow(&other.z), "the momentum comes on top");
        let store = node.z.chain().get_frontier_momentum_store().unwrap();
        let momentum = store.get_frontier_momentum().unwrap().unwrap();
        prices.store(momentum.next_fusion_price as usize, Ordering::SeqCst);
    });
    while raised.load(Ordering::SeqCst) == 0 {
        pillar.slot();
        assert_eq!(pillar.updates(), []);
    }
    // More than twice as much, which is what an update pays.
    assert!(raised.load(Ordering::SeqCst) as u64 > 2 * MIN_RESOURCE_PRICE);
    pillar.on_update_check(|_| ());
    assert_eq!(pillar.slot_with_updates().len(), 4);
}

/// The momentum that Dynamic Plasma starts with still has version 1, so it says no prices. Updates
/// on top of it pay twice the lowest one already, as `ActivePrices` of go-zenon-v1 has it. What
/// that is comes from `update_plasma_is_that_of_go_zenon_v1` in zenon-pillar.
#[test]
fn updates_after_the_activation_momentum_pay_the_lowest_price() {
    let probe = new_mock_zenon_with_params(dynamic_plasma_params());
    activate_dynamic_plasma(&probe);
    let activation = frontier(&probe).height;
    probe.stop_panic();

    // One spork for both, so that the accelerator is due as well.
    let params = dynamic_plasma_params();
    let id = params.spork_ids.dynamic_plasma.spork_id;
    let params = params.with_spork_override(SporkKind::Accelerator, id);
    let pillar = Pillar::new(params.with_update_min_num_momentums(activation));
    activate_dynamic_plasma(&pillar.z);
    assert_eq!(momentum_at(&pillar.z, activation).momentum.version, 1);

    pillar.slot();
    let next = momentum_at(&pillar.z, activation + 1);
    assert_eq!(next.momentum.version, 2);
    let producer = pillar.manager.get_coin_base().unwrap();
    let paid = next.account_blocks.iter();
    let paid = paid.filter(|block| block.address == producer);
    let paid: Vec<_> = paid.map(|b| (b.to_address, b.fused_plasma)).collect();
    assert_eq!(
        paid,
        [
            (PILLAR_CONTRACT, 105_000),
            (STAKE_CONTRACT, 105_000),
            (SENTINEL_CONTRACT, 105_000),
            (LIQUIDITY_CONTRACT, 105_000),
            (ACCELERATOR_CONTRACT, 147_000),
        ]
    );
}

/// An update pays twice the price of the frontier, or all that is left if that is less. That
/// goes into the signed block. The number is that of go-zenon-v1's `ComputeUpdatePlasma` (see
/// `update_plasma_is_that_of_go_zenon_v1` in zenon-pillar).
#[test]
fn an_update_pays_with_all_plasma_that_is_left() {
    const LEFT: u64 = 80_000;
    let params = dynamic_plasma_params().with_update_min_num_momentums(30);
    let pillar = Pillar::new(params);
    activate_dynamic_plasma(&pillar.z);
    pillar.z.insert_momentums_to(30);

    // All of the 10,000 QSR fused for the producer, but for what is left.
    let (z, manager) = (Arc::clone(&pillar.z), Arc::downgrade(&pillar.manager));
    let clock = Arc::clone(&pillar.clock);
    pillar.on_update_check(move |check| {
        if check == 1 {
            // Too late for the momentum, so that the update stays pending.
            clock.advance(Duration::from_millis(3_001));
            let producer = manager.upgrade().unwrap().get_coin_base();
            let key = g::PILLAR_KEYS
                .iter()
                .find(|key| Some(key.address) == producer);
            send_with(&z, key.unwrap(), 10_000 * 2_100 - LEFT);
        }
    });
    assert_eq!(pillar.slot_with_updates(), [PILLAR_CONTRACT]);
    let store = pillar.z.chain().get_frontier_momentum_store().unwrap();
    let momentum = store.get_frontier_momentum().unwrap().unwrap();
    assert_eq!(momentum.next_fusion_price, MIN_RESOURCE_PRICE);

    let updates = pillar.pending_updates();
    let update = updates.last().unwrap();
    assert_eq!(update.to_address, PILLAR_CONTRACT);
    assert_eq!((update.base_plasma, update.fused_plasma), (52_500, LEFT));
}

/// Port of `TestContractUpdater_DynamicPlasmaHeadroomAndUnderpricedReplacement`: when the price has
/// passed what the producer's pending updates pay, the lowest one is made again at the new price.
/// Those above it go with the old one, and are made again as well.
///
/// The prices differ from the Go test, where they are written into the momentums; what the blocks
/// pay is from `update_plasma_is_that_of_go_zenon_v1`.
#[test]
fn updates_that_became_too_cheap_are_made_again() {
    let mut params = dynamic_plasma_params();
    params.default_max_base_plasma_in_momentum = 210_000;
    params.default_fused_plasma_target = 42_000;
    params.default_max_price_change_percent = 100;
    params.default_price_change_denominator = 1;
    let own = Node::new(params.clone().with_update_min_num_momentums(30));
    // Makes no updates itself.
    let other = Node::new(params.with_update_min_num_momentums(1_000));
    activate_dynamic_plasma(&own.z);
    own.z.insert_momentums_to(30);
    let pillar = Pillar::on(Arc::clone(&own.z));
    // Too late for the momentum, so that the updates stay pending.
    let clock = Arc::clone(&pillar.clock);
    pillar.on_update_check(move |check| {
        if check == 1 {
            clock.advance(Duration::from_millis(3_001));
        }
    });

    let contracts = [
        PILLAR_CONTRACT,
        STAKE_CONTRACT,
        SENTINEL_CONTRACT,
        LIQUIDITY_CONTRACT,
    ];
    let paid = |updates: &[AccountBlock]| -> Vec<(Address, u64)> {
        let paid = updates.iter().map(|b| (b.to_address, b.fused_plasma));
        paid.collect()
    };
    assert_eq!(pillar.slot_with_updates(), contracts);
    let producer = pillar.manager.get_coin_base();
    let cheap = pillar.pending_updates();
    assert_eq!(paid(&cheap), contracts.map(|contract| (contract, 105_000)));

    // Momentums of a node that has not seen the updates raise the price fourfold.
    other.follow(&own.z);
    let users = [&*g::USER1, &g::USER2, &g::USER3, &g::USER4, &g::USER5];
    for price in [1, 2] {
        for user in users {
            send_with(&other.z, user, price * 21_000);
            send_with(&other.z, user, price * 21_000);
        }
        other.z.insert_new_momentum();
    }
    assert!(!own.follow(&other.z));
    let store = own.z.chain().get_frontier_momentum_store().unwrap();
    let momentum = store.get_frontier_momentum().unwrap().unwrap();
    assert_eq!(momentum.next_fusion_price, 4 * MIN_RESOURCE_PRICE);

    // As much as in these two blocks leaves the price as it is.
    let keep_the_price = |z: &MockZenonImpl| {
        for user in [&g::USER1, &g::USER2] {
            send_with(z, user, 4 * 21_000);
        }
    };
    while Some(pillar.next_slot().1) != producer {
        other.follow(&own.z);
        keep_the_price(&other.z);
        other.z.insert_new_momentum();
        own.follow(&other.z);
    }
    keep_the_price(&own.z);
    pillar.slot();
    assert_eq!(pillar.updates(), contracts);
    let dear = pillar.pending_updates();
    assert_eq!(paid(&dear), contracts.map(|contract| (contract, 420_000)));
    assert_eq!(dear[0].previous(), cheap[0].previous());
}

/// The accelerator is updated only while its spork is active and its time is not over, the last
/// second included. The expected updates are those that `ContractUpdater.Run` of go-zenon-v1
/// (5bc3368) made at a frontier 290 seconds after the genesis momentum.
#[test]
fn the_accelerator_is_updated_from_its_spork_to_its_end() {
    let without = [
        PILLAR_CONTRACT,
        STAKE_CONTRACT,
        SENTINEL_CONTRACT,
        LIQUIDITY_CONTRACT,
    ];
    let with = [&without[..], &[ACCELERATOR_CONTRACT]].concat();
    let without = without.to_vec();
    let cases = [
        (None, DEFAULT_ACCELERATOR_DURATION, &without),
        (
            Some(SporkKind::Htlc),
            DEFAULT_ACCELERATOR_DURATION,
            &without,
        ),
        (
            Some(SporkKind::BridgeAndLiquidity),
            DEFAULT_ACCELERATOR_DURATION,
            &without,
        ),
        (
            Some(SporkKind::Accelerator),
            DEFAULT_ACCELERATOR_DURATION,
            &with,
        ),
        (Some(SporkKind::Accelerator), 291, &with),
        (Some(SporkKind::Accelerator), 290, &with),
        (Some(SporkKind::Accelerator), 289, &without),
        (Some(SporkKind::Accelerator), 0, &without),
    ];
    for (spork, duration, expected) in cases {
        let params = spork.map_or_else(ProtocolParams::alphanet, spork_params);
        let mut params = params.with_update_min_num_momentums(30);
        params.accelerator_duration = duration;
        let pillar = Pillar::new(params);
        if spork.is_some() {
            activate_spork(&pillar.z);
        }
        pillar.z.insert_momentums_to(28);
        let (chain, seconds) = (pillar.z.chain(), Arc::new(AtomicU64::new(0)));
        let at = Arc::clone(&seconds);
        pillar.on_update_check(move |_| {
            let store = chain.get_frontier_momentum_store().unwrap();
            let frontier = store.get_frontier_momentum().unwrap().unwrap();
            let genesis = store.get_momentum_by_height(1).unwrap().unwrap();
            let since = frontier.timestamp_unix - genesis.timestamp_unix;
            at.store(since, Ordering::SeqCst);
        });
        let case = format!("{spork:?}, {duration} s");
        assert_eq!(&pillar.slot_with_updates(), expected, "{case}");
        assert_eq!(seconds.load(Ordering::SeqCst), 290, "{case}");
    }
}

/// Port of `TestPillarWorker_LateBuildDroppedWithoutCommit`: a momentum gets into the chain at most
/// 3 s after its slot started, and before the last 250 ms of the slot. One that is ready later is
/// dropped as if there had been none, and the next slot has its blocks.
#[test]
fn a_momentum_that_is_ready_too_late_is_dropped() {
    const MS: Duration = Duration::from_millis(1);
    let (three, ten) = (Duration::from_secs(3), Duration::from_secs(10));
    let short = Duration::from_secs(2);
    for (length, ready_after, in_time) in [
        (ten, three, true),
        (ten, three + MS, false),
        (ten, ten - 250 * MS, false),
        (short, short - 251 * MS, true),
        (short, short - 250 * MS, false),
    ] {
        let case = format!("{length:?}, {ready_after:?}");
        let pillar = Pillar::new(ProtocolParams::alphanet());
        send_with(&pillar.z, &g::USER1, 21_000);
        let before = frontier(&pillar.z);
        let (clock, ready) = (
            Arc::clone(&pillar.clock),
            pillar.next_slot().0 + ready_after,
        );
        pillar.on_build(move || clock.set(ready));
        pillar.z.clear_events();
        let slot = pillar.start_slot_after(Duration::ZERO, length);
        slot.wait_blocking();
        assert_eq!(pillar.consensus.builds.load(Ordering::SeqCst), 1, "{case}");
        if in_time {
            assert_eq!(pillar.momentums(), [1], "{case}");
            continue;
        }
        assert!(pillar.momentums().is_empty(), "{case}");
        assert_eq!(frontier(&pillar.z), before, "{case}");

        pillar.on_build(|| ());
        pillar.slot();
        assert_eq!(pillar.momentums(), [1], "{case}");
        assert_eq!(frontier(&pillar.z).height, before.height + 1, "{case}");
    }
}

/// Once a momentum is in the chain it goes out, however late it is by then.
#[test]
fn a_momentum_in_the_chain_goes_out_at_any_time() {
    struct LateAfterInsertion(Arc<MockClock>);
    impl MomentumEventListener for LateAfterInsertion {
        fn insert_momentum(&self, _detailed: &DetailedMomentum) {
            self.0.advance(Duration::from_secs(60));
        }
        fn delete_momentum(&self, _detailed: &DetailedMomentum) {}
    }
    let pillar = Pillar::new(ProtocolParams::alphanet());
    let listener = LateAfterInsertion(Arc::clone(&pillar.clock));
    pillar.z.chain().register(Arc::new(listener));
    pillar.slot();
    assert_eq!(pillar.momentums(), [0]);
}

/// Another node as this one sees it.
#[derive(Debug)]
struct Neighbour;

impl fmt::Display for Neighbour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a neighbour")
    }
}

impl P2pPeer for Neighbour {
    fn id(&self) -> NodeId {
        NodeId::default()
    }
    fn name(&self) -> String {
        self.to_string()
    }
    fn caps(&self) -> Vec<Cap> {
        Vec::new()
    }
    fn remote_addr(&self) -> RemoteAddr {
        RemoteAddr::Custom {
            network: "tcp".into(),
            addr: "127.0.0.1:1".into(),
        }
    }
    fn disconnect(&self, _reason: DiscReason) {}
}

/// Runs `f` on a thread of its own, for as long as something may take that does not wait for a
/// merge.
fn without_waiting<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || tx.send(f()));
    rx.recv_timeout(Duration::from_secs(60))
        .unwrap_or_else(|err| panic!("{what}: {err}"))
}

/// Ends the merges when it goes, so that a test that fails does not wait for them for ever.
struct HeldMerges([Arc<WriteOnceStore>; 2]);

impl Drop for HeldMerges {
    fn drop(&mut self) {
        for store in &self.0 {
            store.stop_merging();
        }
    }
}

/// The store merges its files now and then, and on the main network that takes long. Meanwhile a
/// pillar makes its momentums, which are stored before they go out, and other nodes import them,
/// also in the place of a momentum that is being merged. Nor does a stop wait.
#[test]
fn a_merge_in_the_store_costs_no_slot() {
    let node = Node::new(ProtocolParams::alphanet());
    let z = Arc::clone(&node.z);
    let protocol = Runtime::new().unwrap().block_on(async {
        ProtocolManager::new_with_clock_and_fatal(
            1,
            1,
            Arc::new(node.bridge),
            tokio_now(),
            Arc::new(|msg, err| panic!("the node stops: {msg}: {err:?}")),
            None,
        )
    });
    let version = u64::from(PROTOCOL_VERSIONS[0]);
    let neighbour = Peer::new(version, 1, Arc::new(Neighbour), msg_pipe().0);
    let neighbour = Arc::new(neighbour);
    protocol.peers().register(Arc::clone(&neighbour)).unwrap();
    let broadcaster = new_broadcaster(z.chain(), protocol);
    let pillar = Arc::new(Pillar::with_broadcaster(z, Arc::new(broadcaster)));
    let other = Arc::new(Node::new(ProtocolParams::alphanet()));

    let slot = |what: &str| {
        let before = frontier(&pillar.z);
        let running = pillar.start_slot();
        without_waiting(what, move || running.wait_blocking());
        let made = frontier(&pillar.z);
        assert_eq!(made.height, before.height + 1, "{what}");
        assert!(neighbour.knows_block(&made.hash), "{what}");
        let pool = pillar.z.chain().momentum_pool();
        assert_eq!(pool.frontier_view().frontier(), made, "{what}");
    };
    let follow = |what: &str| {
        let (other, source) = (Arc::clone(&other), Arc::clone(&pillar.z));
        without_waiting(what, move || {
            let replaces = other.follow(&source);
            other.z.chain().drain_storage().unwrap();
            replaces
        })
    };
    send_with(&pillar.z, &g::USER1, 21_000);
    for _ in 0..4 {
        slot("before the merge");
    }
    follow("before the merge");
    // One that no other node has.
    send_with(&other.z, &g::USER2, 21_000);
    produce(&other.z);
    other.z.chain().drain_storage().unwrap();

    let stores = [&pillar.z, &other.z].map(|z| z.chain().momentum_pool().write_once());
    let stores = HeldMerges(stores);
    for store in &stores.0 {
        store.hold_a_merge(0);
    }
    slot("beside the merge");
    send_with(&pillar.z, &g::USER3, 21_000);
    slot("with a block");
    assert!(follow("a rollback into the merge"));
    slot("after that");
    assert!(!follow("an import"));

    stores.0[0].let_the_merge_go();
    slot("with what was merged");
    let pool = pillar.z.chain().momentum_pool();
    for height in 1..=frontier(&pillar.z).height {
        let id = id_at(&pillar.z, height).unwrap();
        let store = pool.get_momentum_store(id).unwrap();
        let by_hash = store.get_momentum_by_hash(id.hash).unwrap().unwrap();
        assert_eq!(by_hash.identifier(), id);
    }
    // The merge in the other store has not ended.
    without_waiting("a stop", move || other.z.stop_panic());
}

/// A slot that is late when it wants to build does not wait for an import to finish first.
#[test]
fn a_late_slot_does_not_wait_for_the_insert_lock() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    let chain = pillar.z.chain();
    let insert = chain.acquire_insert("an import");
    let slot = pillar.start_slot_after(Duration::from_millis(3_001), Duration::from_secs(10));
    let ended = pillar
        .runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), slot.wait()).await });
    drop(insert);
    assert!(ended.is_ok(), "the slot waits");
    assert_eq!(pillar.consensus.builds.load(Ordering::SeqCst), 0);
}

/// Nor does it build a momentum if the import took so long that it is late then.
#[test]
fn a_slot_that_waited_too_long_for_the_insert_lock_builds_nothing() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    let chain = pillar.z.chain();
    let (on_create, at_the_lock) = mpsc::channel();
    *pillar.network.on_create.lock().unwrap() = Some(on_create);
    let insert = chain.acquire_insert("an import");
    let slot = pillar.start_slot();
    // It was in time when it looked before the lock.
    at_the_lock.recv().unwrap();
    pillar.clock.advance(Duration::from_millis(3_001));
    drop(insert);
    slot.wait_blocking();
    assert_eq!(pillar.consensus.builds.load(Ordering::SeqCst), 0);
    assert!(pillar.momentums().is_empty());
}

/// A momentum is built where the broadcaster has the insert lock, which it keeps until the momentum
/// is in: after an import between the two the work would be for nothing.
#[test]
fn a_momentum_is_built_and_inserted_under_one_lock() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    let chain = pillar.z.chain();
    let (seen, builds) = mpsc::channel();
    let building = Arc::clone(&chain);
    pillar.on_build(move || {
        // A block that does not wait for the lock finds it taken.
        let refused = building.admit_account_block(AdmissionWaitPolicy::NO_WAIT, |attempt| {
            attempt.insert(
                "a block",
                AccountBlockTransaction::new(AccountBlock::default(), Patch::default()),
                PriceGrace::Strict,
            )
        });
        let taken = matches!(refused, Err(ChainError::AdmissionReorgInProgress));
        seen.send(taken).unwrap();
    });
    for height in 2..=6 {
        pillar.slot();
        assert_eq!(builds.recv(), Ok(true));
        let store = chain.get_frontier_momentum_store().unwrap();
        assert_eq!(store.identifier().unwrap().height, height);
    }
}

/// The blocks of an account are executed one after the other, each on what the one before it left
/// (`perAccountOverlays` of `ContentSelector.SelectAndBuildMomentum`). The pool would put that
/// state together from all the blocks below, for every one of them.
#[test]
fn the_blocks_of_a_momentum_are_executed_once_and_not_on_states_of_the_pool() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    pillar.call(&g::USER1, PLASMA_CONTRACT);
    pillar.slot();
    let sends: Vec<HashHeight> = [&g::USER1, &g::USER2, &g::USER1, &g::USER1]
        .map(|user| send_with(&pillar.z, user, 21_000).identifier())
        .into();
    let hooks = ChainTestHooks::new();
    pillar.z.chain().set_test_hooks(Arc::clone(&hooks));
    assert_eq!(pillar.slot(), [PLASMA_CONTRACT]);

    let detailed = momentum_at(&pillar.z, frontier(&pillar.z).height);
    let confirmed = detailed.account_blocks.iter().map(AccountBlock::identifier);
    let confirmed: BTreeSet<_> = confirmed.collect();
    assert_eq!(confirmed.len(), 5);
    let executed = hooks.force_added();
    assert_eq!(executed.len(), confirmed.len());
    assert_eq!(executed.into_iter().collect::<BTreeSet<_>>(), confirmed);
    let of_the_pool = hooks.pool_states();
    let sends_below = sends.iter().filter(|send| of_the_pool.contains(send));
    assert_eq!(sends_below.count(), 0, "executed on a state of the pool");
}

/// Port of `TestSelectAndBuildMomentum_AlignsAccountBlocksWithContent_MixedEmbeddedAndUsers`: the
/// blocks of a momentum come in the order of its content, not in that of their selection. So what
/// goes to other nodes is, byte for byte, what they get from the store later.
#[test]
fn the_blocks_of_a_momentum_are_in_the_order_of_its_content() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    for contract in [PLASMA_CONTRACT, PILLAR_CONTRACT] {
        pillar.call(&g::USER1, contract);
    }
    pillar.slot();
    // The account that comes last pays most, and is selected first.
    let mut users = [&*g::USER1, &g::USER2, &g::USER3, &g::USER4];
    users.sort_by_key(|user| user.address);
    for (user, price) in users.iter().zip(1..) {
        send_with(&pillar.z, user, price * 21_000);
    }
    send_with(&pillar.z, users[0], 21_000);
    pillar.slot();

    let built = pillar.network.built.lock().unwrap().take().unwrap();
    let content = built.momentum.content.iter().copied();
    assert!(content.eq(built.account_blocks.iter().map(AccountBlock::header)));
    let (receives, sends): (Vec<_>, Vec<_>) = built
        .account_blocks
        .iter()
        .partition(|block| is_embedded_address(block.address));
    assert_eq!((receives.len(), sends.len()), (2, 5));
    let stored = momentum_at(&pillar.z, built.momentum.height);
    assert_eq!(
        encode_detailed_momentum(&built).unwrap(),
        encode_detailed_momentum(&stored).unwrap()
    );
}

/// A slot first lets the contracts receive, then updates them, and makes its momentum last, so
/// that the momentum has these blocks already (`PillarWorker.ProduceSlot`).
#[test]
fn a_momentum_has_the_receives_and_updates_of_its_own_slot() {
    let params = ProtocolParams::alphanet().with_update_min_num_momentums(2);
    let pillar = Pillar::new(params);
    pillar.call(&g::USER1, PLASMA_CONTRACT);
    pillar.z.insert_new_momentum();
    pillar.slot();
    let journal: Vec<_> = pillar
        .z
        .events()
        .into_iter()
        .map(|event| match event {
            MockEvent::AccountBlockInserted { to_address, .. } => Ok(to_address),
            MockEvent::MomentumInserted { blocks, .. } => Err(blocks),
            MockEvent::AccountBlockRejected { reason, .. } => panic!("{reason}"),
        })
        .collect();
    let receive = Address::default();
    assert_eq!(
        journal,
        [
            Ok(receive),
            Ok(PILLAR_CONTRACT),
            Ok(STAKE_CONTRACT),
            Ok(SENTINEL_CONTRACT),
            Ok(LIQUIDITY_CONTRACT),
            Err(5),
        ]
    );
    let momentum = momentum_at(&pillar.z, frontier(&pillar.z).height);
    let receives = momentum.account_blocks.iter().filter(|block| {
        block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE && block.address == PLASMA_CONTRACT
    });
    assert_eq!(receives.count(), 1);
    assert_eq!(pillar.z.chain().get_all_uncommitted_account_blocks(), []);
}

/// Port of `TestPillarWorker_ProduceSlotAnchorsDelayedEmbeddedReceives`: a receive that is late
/// sees the chain as of the momentum that has its send, not that of the producer, and another node
/// accepts the momentum with it. Here it is a cancel of fused QSR from before it was due.
#[test]
fn late_receives_see_the_momentum_of_their_sends() {
    const FAILED: [u8; 8] = 2_u64.to_be_bytes();
    let params = ProtocolParams::alphanet().with_fuse_expiration(5);
    let other = Node::new(params.clone());
    let pillar = Pillar::new(params);
    let z = &pillar.z;
    let fused = [(); 2].map(|()| pillar.call(&g::USER1, PLASMA_CONTRACT).hash);
    let cancel = |id: Hash| {
        let cancel = AccountBlock {
            address: g::USER1.address,
            to_address: PLASMA_CONTRACT,
            data: ABI_PLASMA
                .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::Hash(id)])
                .unwrap(),
            ..AccountBlock::default()
        };
        z.insert_send_block(cancel, None, SKIP_VM_CHANGES).unwrap();
    };
    let receives = || -> Vec<(HashHeight, [u8; 8])> {
        let blocks = momentum_at(z, frontier(z).height)
            .account_blocks
            .into_iter();
        let receives = blocks.filter(|block| block.block_type == BLOCK_TYPE_CONTRACT_RECEIVE);
        let results = receives.map(|b| (b.momentum_acknowledged, b.data.try_into().unwrap()));
        results.collect()
    };
    z.insert_new_momentum();
    let due = frontier(z).height + 5;
    z.insert_new_momentum();

    for id in fused {
        cancel(id);
    }
    z.hold_inserts_for(Some(PLASMA_CONTRACT));
    z.insert_new_momentum();
    let confirmed = frontier(z);
    assert!(confirmed.height < due);
    z.insert_momentums_to(due + 1);
    z.hold_inserts_for(None);
    assert_eq!(pillar.slot(), [PLASMA_CONTRACT; 2]);
    assert_eq!(receives(), [(confirmed, FAILED); 2]);
    other.follow(z);

    // By now they are due.
    for id in fused {
        cancel(id);
    }
    z.insert_new_momentum();
    let confirmed = frontier(z);
    pillar.slot();
    assert_eq!(receives(), [(confirmed, 1_u64.to_be_bytes()); 2]);
    other.follow(z);
}

/// What goes wrong with the receives and updates of a slot does not cost it its momentum.
#[test]
fn a_slot_whose_receives_and_updates_fail_has_a_momentum() {
    let params = ProtocolParams::alphanet().with_update_min_num_momentums(2);
    let pillar = Pillar::new(params);
    pillar.call(&g::USER1, PLASMA_CONTRACT);
    pillar.z.insert_new_momentum();
    let chain = pillar.z.chain();
    pillar.on_execution(move |_| pass_through_a_reorg(&chain));
    let chain = pillar.z.chain();
    pillar.on_update_check(move |_| pass_through_a_reorg(&chain));
    assert_eq!(pillar.slot(), []);
    assert_eq!(pillar.updates(), []);
    assert_eq!(pillar.momentums(), [0]);
}

/// The receives of a slot may take longer than the momentum has time. The next one has them then.
#[test]
fn slow_receives_leave_no_time_for_the_momentum() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    pillar.call(&g::USER1, PLASMA_CONTRACT);
    pillar.z.insert_new_momentum();
    let clock = Arc::clone(&pillar.clock);
    pillar.on_execution(move |_| clock.advance(Duration::from_millis(3_001)));
    assert_eq!(pillar.slot(), [PLASMA_CONTRACT]);
    assert!(pillar.momentums().is_empty());
    assert_eq!(pillar.slot(), []);
    assert_eq!(pillar.momentums(), [1]);
}

/// A slot does nothing in its last 250 ms.
#[test]
fn a_slot_that_is_over_does_nothing() {
    for (delay, receives) in [(9_749, 1), (9_750, 0)] {
        let pillar = Pillar::new(ProtocolParams::alphanet());
        pillar.call(&g::USER1, PLASMA_CONTRACT);
        pillar.z.insert_new_momentum();
        pillar.z.clear_events();
        let slot = pillar.start_slot_after(Duration::from_millis(delay), Duration::from_secs(10));
        slot.wait_blocking();
        assert_eq!(pillar.receives().len(), receives, "{delay} ms");
        assert!(pillar.momentums().is_empty(), "{delay} ms");
    }
}

/// Whatever a slot is doing when its last 250 ms begin, it makes no further block after that. It
/// looks at the clock itself, as nobody may have stopped it yet.
#[test]
fn a_slot_makes_nothing_after_its_end() {
    const END: Duration = Duration::from_millis(9_750);
    let params = ProtocolParams::alphanet().with_update_min_num_momentums(3);
    let after_receive = Pillar::new(params.clone());
    let clock = Arc::clone(&after_receive.clock);
    after_receive.on_execution(move |_| clock.advance(END));
    let after_last_receive = Pillar::new(params.clone());
    let clock = Arc::clone(&after_last_receive.clock);
    after_last_receive.on_execution(move |execution| {
        if execution == 2 {
            clock.advance(END);
        }
    });
    let after_update = Pillar::new(params);
    let clock = Arc::clone(&after_update.clock);
    after_update.on_update_check(move |_| clock.advance(END));

    for (pillar, calls, receives, updates) in [
        (after_receive, 2, 1, 0),
        (after_last_receive, 2, 2, 0),
        (after_update, 0, 0, 1),
    ] {
        let case = format!("{calls} calls, {receives} receives, {updates} updates");
        pillar.z.insert_new_momentum();
        for contract in [PLASMA_CONTRACT, PILLAR_CONTRACT].into_iter().take(calls) {
            pillar.call(&g::USER1, contract);
        }
        pillar.z.insert_new_momentum();
        assert_eq!(pillar.slot().len(), receives, "{case}");
        assert_eq!(pillar.updates().len(), updates, "{case}");
        assert!(pillar.momentums().is_empty(), "{case}");
    }
}

/// A slot waits for the one before. By then the node may have to sync, or the slot may be over.
#[test]
fn a_slot_that_waited_for_another_looks_again() {
    enum Meanwhile {
        Nothing,
        NotReady,
        Over,
    }
    for meanwhile in [Meanwhile::Nothing, Meanwhile::NotReady, Meanwhile::Over] {
        let pillar = Pillar::new(ProtocolParams::alphanet());
        pillar.call(&g::USER1, PLASMA_CONTRACT);
        pillar.call(&g::USER1, PILLAR_CONTRACT);
        pillar.z.insert_new_momentum();
        pillar.z.clear_events();
        let executions = Arc::new(AtomicUsize::new(0));
        let (enter, inside) = mpsc::channel();
        let (go_on, wait) = mpsc::channel();
        let (seen, wait) = (Arc::clone(&executions), Mutex::new(wait));
        let limit = Duration::from_secs(10);
        pillar.on_execution(move |execution| {
            seen.store(execution, Ordering::SeqCst);
            if execution == 1 {
                enter.send(()).unwrap();
                let _ = wait.lock().unwrap().recv_timeout(limit);
            }
        });
        let first = pillar.start_slot();
        inside.recv_timeout(limit).expect("the first slot receives");
        let second = pillar.start_slot();
        let has_work = match meanwhile {
            Meanwhile::Nothing => true,
            Meanwhile::NotReady => {
                pillar.network.ready.store(false, Ordering::SeqCst);
                false
            }
            Meanwhile::Over => {
                pillar.clock.advance(Duration::from_millis(9_750));
                false
            }
        };
        first.force_stop();
        go_on.send(()).unwrap();
        first.wait_blocking();
        second.wait_blocking();
        assert_eq!(executions.load(Ordering::SeqCst) > 1, has_work);
        assert_eq!(!pillar.momentums().is_empty(), has_work);
    }
}

fn wait_until(mut is_so: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !is_so() {
        assert!(Instant::now() < end, "it never happens");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The third tick after the genesis time, whose elections depend on the last momentum of the
/// first one: the start of each slot and whose it is, as `z` sees it.
fn third_tick(z: &MockZenonImpl) -> Vec<(SystemTime, Address)> {
    let start = momentum_at(z, 1).momentum.timestamp_time() + Duration::from_secs(600);
    let slots = (0..30).map(|slot| start + Duration::from_secs(10) * slot);
    let producer = |time| z.consensus().get_momentum_producer(time).unwrap();
    slots.map(|time| (time, producer(time))).collect()
}

/// A node that lacks the last momentums before the proof time of the third tick, or has others,
/// and the node that has the chain.
fn behind(has_others: bool) -> (Node, Node) {
    let params = ProtocolParams::alphanet();
    let [node, ahead] = [(); 2].map(|()| Node::new(params.clone()));
    ahead.z.insert_momentums_to(3);
    node.follow(&ahead.z);
    if has_others {
        node.z.insert_momentum_after(1);
        node.z.insert_momentum_after(40);
    }
    ahead.z.insert_momentums_to(6);
    ahead.z.insert_momentum_after(40);
    (node, ahead)
}

/// A pillar that starts in its own slot makes its momentum (go-zenon-v1 `internal/node/node.go`,
/// `startSlotSchedulerLocked`). Consensus used to tell it when a slot began, which was before the
/// pillar of a node that starts listened.
#[test]
fn a_pillar_that_starts_in_its_own_slot_makes_its_momentum() {
    let pillar = Pillar::new(ProtocolParams::alphanet());
    let (start_time, producer) = pillar.next_slot();
    pillar.clock.set(start_time + Duration::from_millis(1_500));
    pillar.start(producer);
    makes_one_momentum(&pillar, start_time, producer);
}

/// Waits for the momentum of `producer` in the slot of `start_time`, the first one after the
/// genesis. It makes none in a slot of another one.
fn makes_one_momentum(pillar: &Pillar, start_time: SystemTime, producer: Address) {
    wait_until(|| frontier(&pillar.z).height == 2);
    let made = momentum_at(&pillar.z, 2).momentum;
    assert_eq!(
        (made.timestamp_time(), made.producer()),
        (start_time, producer)
    );

    let producer_at = |time| pillar.consensus.get_momentum_producer(time).unwrap();
    let foreign = (1..30)
        .map(|slot| start_time + Duration::from_secs(10) * slot)
        .find(|&time| producer_at(time) != producer);
    pillar.set_time(foreign.expect("a slot of another pillar"));
    pillar.settle();
    assert_eq!(pillar.consensus.builds.load(Ordering::SeqCst), 1);
}

/// A clock that is corrected costs a pillar no slot. Consensus used to sleep until a slot began.
/// If the clock was set back meanwhile, it told the pillar too early, which refused the slot, and
/// nobody told it again. A clock can also go back after the pillar has asked. That is no reason to
/// give up the slot (go-zenon-v1 `PillarWorker.ProduceSlot`).
#[test]
fn a_corrected_clock_costs_no_slot() {
    for goes_back in [false, true] {
        let pillar = Pillar::new(ProtocolParams::alphanet());
        let (start_time, producer) = pillar.next_slot();
        let early = start_time - Duration::from_micros(8);
        pillar.clock.set(early);
        pillar.start(producer);
        pillar.settle();
        assert_eq!(pillar.consensus.builds.load(Ordering::SeqCst), 0);

        if goes_back {
            let clock = Arc::clone(&pillar.clock);
            pillar.on_slot(move |slot| {
                if slot.start_time == start_time {
                    clock.set(early);
                }
            });
        }
        pillar.clock.set(start_time);
        makes_one_momentum(&pillar, start_time, producer);
    }
}

/// The momentums that a node takes from others while a tick runs can change whose slots are left
/// in it. A pillar then leaves the slots that were its own on the old chain, which used to cost it
/// a momentum that others refuse, and makes those that are its own on the new one.
#[test]
fn a_pillar_goes_by_the_chain_that_it_has_now() {
    for has_others in [false, true] {
        let (node, ahead) = behind(has_others);
        let (old, new) = (third_tick(&node.z), third_tick(&ahead.z));
        let pillar = Pillar::on(Arc::clone(&node.z));
        let (lost, producer) = (0..29)
            .map(|slot| (slot, old[slot].1))
            .find(|&(slot, producer)| {
                let is_free = |slot: usize| old[slot].1 != producer && new[slot].1 != producer;
                slot > 0 && new[slot].1 != producer && is_free(slot - 1)
            })
            .expect("a slot that changes hands");
        let won = (lost + 1..30)
            .find(|&slot| new[slot].1 == producer && old[slot].1 != producer)
            .expect("one that it gets");

        // It has asked for the slots of this tick before the other chain comes.
        pillar.set_time(old[lost - 1].0);
        pillar.start(producer);
        pillar.settle();
        assert_eq!(node.follow(&ahead.z), has_others);
        let height = frontier(&node.z).height;

        pillar.set_time(old[lost].0);
        pillar.settle();
        assert_eq!(pillar.consensus.builds.load(Ordering::SeqCst), 0);

        pillar.set_time(new[won].0);
        wait_until(|| frontier(&node.z).height > height);
        assert!(!ahead.follow(&node.z));
        let made = momentum_at(&ahead.z, height + 1).momentum;
        assert_eq!((made.timestamp_time(), made.producer()), new[won]);
        ahead.z.stop_panic();
    }
}

/// The same in the slot that runs: it was that of another pillar when it began.
#[test]
fn a_slot_can_become_ours_while_it_runs() {
    for has_others in [false, true] {
        let (node, ahead) = behind(has_others);
        let (old, new) = (third_tick(&node.z), third_tick(&ahead.z));
        let pillar = Pillar::on(Arc::clone(&node.z));
        let won = (0..30).find(|&slot| new[slot].1 != old[slot].1);
        let (start_time, producer) = new[won.expect("a slot that changes hands")];
        pillar.set_time(start_time);
        pillar.start(producer);
        pillar.settle();
        assert_eq!(pillar.consensus.builds.load(Ordering::SeqCst), 0);

        assert_eq!(node.follow(&ahead.z), has_others);
        let height = frontier(&ahead.z).height;
        wait_until(|| frontier(&node.z).height > height);
        assert!(!ahead.follow(&node.z));
        let made = momentum_at(&ahead.z, height + 1).momentum;
        assert_eq!(
            (made.timestamp_time(), made.producer()),
            (start_time, producer)
        );
        ahead.z.stop_panic();
    }
}
