//! What a pillar puts into its momentums, on real chains (go-zenon-v1 `internal/pillar`): the
//! producer's node, and a second one that has seen none of the blocks and imports each momentum.

use std::collections::BTreeSet;
use std::sync::Arc;

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::MAX_DATA_LENGTH;
use zenon_abi::definition::{
    ABI_PLASMA, ABI_SPORK, FUSE_METHOD_NAME, SPORK_ACTIVATE_METHOD_NAME, SPORK_CREATE_METHOD_NAME,
};
use zenon_common::math::WireInt;
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::types::{
    Hash, HashHeight, PLASMA_CONTRACT, QSR_TOKEN_STANDARD, SPORK_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::{Consensus, ConsensusError, ConsensusVerifier};
use zenon_genesis::mock as g;
use zenon_node::mock::{new_mock_zenon_with_params, MockZenon, MockZenonImpl, SKIP_VM_CHANGES};
use zenon_node::zenon::Zenon;
use zenon_nom::{
    account_block_rlp_length, decode_detailed_momentum, encode_detailed_momentum, AccountBlock,
    DetailedMomentum, Momentum,
};
use zenon_pillar::content_selector::{worst_case_momentum_header_size, LIST_PREFIX_ALLOWANCE};
use zenon_protocol::{
    new_chain_bridge_with_clock, tokio_now, ChainBridgeImpl, ChainManager,
    MAX_DETAILED_MOMENTUM_WIRE_SIZE,
};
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

/// A node with an empty pool that imports what the producers' node makes.
struct Follower {
    z: Arc<MockZenonImpl>,
    bridge: ChainBridgeImpl,
}

impl Follower {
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

    /// Imports every momentum of `producer` that is new here, as it comes over the wire.
    fn follow(&self, producer: &MockZenonImpl) {
        for height in frontier(&self.z).height + 1..=frontier(producer).height {
            let wire = encode_detailed_momentum(&momentum_at(producer, height)).unwrap();
            assert!(wire.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE);
            let detailed = Arc::new(decode_detailed_momentum(&wire).unwrap());
            assert!(self
                .z
                .chain()
                .get_all_uncommitted_account_blocks()
                .is_empty());
            let (_, err) = self.bridge.insert_chain(&[Arc::clone(&detailed)]);
            assert!(err.is_none(), "momentum {height} is refused: {err:?}");
            assert_eq!(frontier(&self.z), detailed.momentum.identifier());
        }
    }
}

fn frontier(z: &MockZenonImpl) -> HashHeight {
    z.chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap()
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
    let follower = Follower::new(params);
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
    let follower = Follower::new(params);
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
