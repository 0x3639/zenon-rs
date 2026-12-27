//! What a pillar puts into its momentums, on real chains (go-zenon-v1 `internal/pillar`): the
//! producer's node, and a second one that has seen none of the blocks and imports each momentum.

use std::collections::BTreeSet;
use std::sync::Arc;

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::MAX_DATA_LENGTH;
use zenon_abi::definition::{
    ABI_PILLARS, ABI_PLASMA, ABI_SPORK, ABI_STAKE, DELEGATE_METHOD_NAME, FUSE_METHOD_NAME,
    SPORK_ACTIVATE_METHOD_NAME, SPORK_CREATE_METHOD_NAME, STAKE_METHOD_NAME,
};
use zenon_common::cancel::CancellationToken;
use zenon_common::math::WireInt;
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::types::{
    is_embedded_address, Hash, HashHeight, PILLAR_CONTRACT, PLASMA_CONTRACT, QSR_TOKEN_STANDARD,
    SPORK_CONTRACT, STAKE_CONTRACT, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{Consensus, ConsensusError, ConsensusVerifier};
use zenon_genesis::mock as g;
use zenon_node::mock::{new_mock_zenon_with_params, MockZenon, MockZenonImpl, SKIP_VM_CHANGES};
use zenon_node::zenon::Zenon;
use zenon_nom::{
    account_block_rlp_length, decode_detailed_momentum, encode_detailed_momentum, AccountBlock,
    AccountBlockTransaction, DetailedMomentum, Momentum, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_USER_RECEIVE, BLOCK_TYPE_USER_SEND,
};
use zenon_pillar::content_selector::{worst_case_momentum_header_size, LIST_PREFIX_ALLOWANCE};
use zenon_pow::dp::MIN_RESOURCE_PRICE;
use zenon_protocol::{
    new_chain_bridge_with_clock, tokio_now, ChainBridgeImpl, ChainManager, TxPool,
    MAX_DETAILED_MOMENTUM_WIRE_SIZE,
};
use zenon_testkit::WyRand;
use zenon_vm::verifier::{new_verifier_with_params, VerifierError};
use zenon_vm::{canonical_base_plasma_with_params, VmExecError};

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
        let z = new_mock_zenon_with_params(params);
        let params = z.params();
        let plasma_params = Arc::clone(&params);
        let verifier = new_verifier_with_params(
            z.chain(),
            Some(z.consensus()),
            Arc::new(move |chain, block| {
                let chain = chain.expect("the verifier has a chain");
                canonical_base_plasma_with_params(chain, block, Arc::clone(&plasma_params)).map_err(
                    |err| match err {
                        VmExecError::Verifier(err) => err,
                        err => VerifierError::Other(err.to_string()),
                    },
                )
            }),
            params,
        );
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
    let args = ["dynamic-plasma".into(), "a description".into()];
    spork_call(z, SPORK_CREATE_METHOD_NAME, &args)
}

/// Parameters under which [`activate_dynamic_plasma`] does so.
fn dynamic_plasma_params() -> ProtocolParams {
    let probe = new_mock_zenon_with_params(ProtocolParams::alphanet());
    let id = create_first_spork(&probe);
    probe.stop_panic();
    ProtocolParams::alphanet().with_spork_override(SporkKind::DynamicPlasma, id)
}

fn activate_dynamic_plasma(z: &MockZenonImpl) {
    let spork = z.params().spork_ids.dynamic_plasma;
    let id = create_first_spork(z);
    assert_eq!(id, spork.spork_id);
    z.insert_new_momentum();
    z.insert_new_momentum();
    spork_call(z, SPORK_ACTIVATE_METHOD_NAME, &[id.into()]);
    for _ in 0..30 {
        z.insert_new_momentum();
        let store = z.chain().get_frontier_momentum_store().unwrap();
        if store.is_spork_active(&spork).unwrap() {
            return;
        }
    }
    panic!("dynamic plasma is not active");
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

/// go-zenon-v1 executes every block again when it selects, with the state of the momentum it makes
/// (`validateBlock`). Here a block is verified on its way into the pool. The pool drops those whose
/// acknowledged momentum is gone or too old, and the selector leaves out those that have become too
/// cheap. So no momentum is made that another node refuses.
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
