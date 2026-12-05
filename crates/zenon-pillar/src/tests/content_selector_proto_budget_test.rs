//! Port of Go `pillar/content_selector_proto_budget_test.go`.

use zenon_abi::definition::PlasmaVariables;
use zenon_common::math::WireInt;
use zenon_common::types::{Address, Hash, HashHeight, ZNN_TOKEN_STANDARD};
use zenon_nom::{AccountBlock, Momentum, Nonce, BLOCK_TYPE_USER_SEND};
use zenon_pow::DynamicPlasma;
use zenon_protocol::MAX_DETAILED_MOMENTUM_WIRE_SIZE;
use zenon_vm::verifier::MAX_MOMENTUM_CONTENT_BYTES;

use crate::content_selector::{
    block_proto_size, block_wire_size, content_entry_size, new_momentum_content_selector,
    worst_case_momentum_header_size, LIST_PREFIX_ALLOWANCE,
};

// Builds a fully populated empty-Data user send with small integer fields
// (low heights, a 1-unit amount), the shape for which the protobuf encoding
// (what the verifier's content byte bound sums) is larger than the RLP
// encoding plus content entry (what the RLP wire budget sums).
fn realistic_empty_data_send(addr: Address, height: u64) -> AccountBlock {
    let mut h_bytes = [0u8; 32];
    for (i, b) in h_bytes.iter_mut().enumerate() {
        *b = 0x80u8.wrapping_add(i as u8);
    }
    let h = Hash(h_bytes);
    let pk: Vec<u8> = (0u8..32).map(|i| 0x40u8.wrapping_add(i)).collect();
    let sig: Vec<u8> = (0u8..64).map(|i| 0x20u8.wrapping_add(i)).collect();
    AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        hash: h,
        previous_hash: h,
        height,
        momentum_acknowledged: HashHeight { hash: h, height: 1 },
        address: addr,
        to_address: addr,
        amount: WireInt::from(1u64),
        token_standard: ZNN_TOKEN_STANDARD,
        fused_plasma: 21000,
        base_plasma: 21000,
        nonce: Nonce::new([1, 2, 3, 4, 5, 6, 7, 8]),
        public_key: pk,
        signature: sig,
        ..Default::default()
    }
}

// Feeds the selector enough realistic empty-Data user sends to fill the RLP
// wire budget and checks that the selection also respects the verifier's
// protobuf content bound.
#[test]
fn test_content_proto_budget_rlp_fill_stays_under_verifier_bound() {
    let config = PlasmaVariables {
        max_base_plasma_in_momentum: 21000 * 30000,
        ..Default::default()
    };
    let cs = new_momentum_content_selector(DynamicPlasma::new(
        &Momentum {
            next_fusion_price: 1000,
            next_work_price: 1000,
            version: 2,
            ..Default::default()
        },
        config,
    ));
    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let addr2 = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");

    let sample = realistic_empty_data_send(addr1, 1);
    let rlp_per = block_wire_size(&sample).unwrap() + content_entry_size(&sample);
    let proto_per = block_proto_size(&sample).unwrap();
    assert!(
        proto_per > rlp_per,
        "test setup: protobuf size {proto_per} not larger than RLP block+entry {rlp_per}"
    );

    // Enough blocks to overfill the RLP budget by a margin.
    let num_blocks = (MAX_DETAILED_MOMENTUM_WIRE_SIZE / rlp_per) * 11 / 10 + 1;
    let mut blocks = Vec::with_capacity(num_blocks);
    for i in 0..num_blocks {
        let addr = if i % 2 == 1 { addr2 } else { addr1 };
        blocks.push(realistic_empty_data_send(addr, 1 + (i / 2) as u64));
    }

    // Self-check: the RLP budget alone admits more protobuf bytes than the
    // verifier allows, so the protobuf budget is the binding one here.
    let mut rlp_only = worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE;
    let mut rlp_only_proto = 0usize;
    for b in &blocks {
        if rlp_only + rlp_per > MAX_DETAILED_MOMENTUM_WIRE_SIZE {
            break;
        }
        rlp_only += rlp_per;
        rlp_only_proto += block_proto_size(b).unwrap();
    }
    assert!(
        rlp_only_proto > MAX_MOMENTUM_CONTENT_BYTES,
        "test setup: an RLP-budget fill is only {rlp_only_proto} protobuf bytes, under the verifier bound {MAX_MOMENTUM_CONTENT_BYTES}"
    );

    let refs: Vec<&AccountBlock> = blocks.iter().collect();
    let to_commit = cs.filter_blocks_to_commit(&refs);
    assert!(!to_commit.is_empty(), "selector committed nothing");

    let mut total = 0usize;
    for b in &to_commit {
        let data = b.serialize().expect("serialize");
        total += data.len();
    }
    assert!(
        total <= MAX_MOMENTUM_CONTENT_BYTES,
        "selected content is {total} protobuf bytes, over the verifier bound {MAX_MOMENTUM_CONTENT_BYTES} by {}",
        total - MAX_MOMENTUM_CONTENT_BYTES
    );
}
