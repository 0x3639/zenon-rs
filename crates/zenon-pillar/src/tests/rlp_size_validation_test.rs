//! Port of Go `pillar/rlp_size_validation_test.go`.

use zenon_abi::definition::PlasmaVariables;
use zenon_common::math::WireInt;
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight};
use zenon_nom::{
    encode_detailed_momentum, encode_momentum, AccountBlock, DetailedMomentum, Momentum,
    MomentumContent, BLOCK_TYPE_USER_SEND,
};
use zenon_pow::DynamicPlasma;
use zenon_protocol::MAX_DETAILED_MOMENTUM_WIRE_SIZE;

use crate::content_selector::{
    block_wire_size, content_entry_size, new_momentum_content_selector,
    worst_case_momentum_header_size, ContentSelector, MomentumContentSelector,
    LIST_PREFIX_ALLOWANCE,
};

fn new_test_content_selector() -> MomentumContentSelector {
    let config = PlasmaVariables {
        max_base_plasma_in_momentum: 21000 * 10000,
        ..Default::default()
    };
    let previous_momentum = Momentum {
        next_fusion_price: 1000,
        next_work_price: 1000,
        version: 2,
        ..Default::default()
    };
    new_momentum_content_selector(DynamicPlasma::new(&previous_momentum, config))
}

fn hash_prefix(bytes: &[u8]) -> Hash {
    let mut h = [0u8; 32];
    h[..bytes.len()].copy_from_slice(bytes);
    Hash(h)
}

// Verifies that the worst-case momentum header size used in filterBlocksToCommit
// is large enough to cover any real populated momentum header.
#[test]
fn test_content_byte_budget_momentum_header_size() {
    let worst_case = worst_case_momentum_header_size();
    assert!(
        worst_case > 0,
        "worst_case_momentum_header_size() = {worst_case}, expected positive"
    );

    let real_m = Momentum {
        version: 2,
        chain_identifier: 1,
        hash: hash_prefix(&[1, 2, 3]),
        previous_hash: hash_prefix(&[4, 5, 6]),
        height: 14419042,
        timestamp_unix: 1728867600,
        content: MomentumContent::empty(),
        changes_hash: hash_prefix(&[7, 8, 9]),
        public_key: vec![0u8; 32],
        signature: vec![0u8; 64],
        next_fusion_price: 1000000,
        next_work_price: 500000,
        ..Default::default()
    };
    let real_encoded = encode_momentum(&real_m);
    assert!(
        real_encoded.len() <= worst_case,
        "real populated header ({}) exceeds worst-case estimate ({worst_case})",
        real_encoded.len()
    );
}

// Verifies that the selector's size estimate (worst-case header + per-block costs)
// is always >= the actual RLP-encoded size of the final populated DetailedMomentum.
#[test]
fn test_content_byte_budget_envelope_covers_populated_momentum() {
    let addr = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    for n in [1usize, 10, 50] {
        let mut blocks = Vec::with_capacity(n);
        let mut content = Vec::with_capacity(n);
        for i in 0..n {
            let mut b = AccountBlock {
                version: 1,
                chain_identifier: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                height: (i + 1) as u64,
                address: addr,
                data: vec![0u8; 1000],
                fused_plasma: 21000,
                base_plasma: 21000,
                total_plasma: 21000,
                ..Default::default()
            };
            b.hash = b.compute_hash();
            content.push(AccountHeader {
                address: b.address,
                hash_height: HashHeight {
                    hash: b.hash,
                    height: b.height,
                },
            });
            blocks.push(b);
        }

        // Selector's estimate (replicates filter_blocks_to_commit's arithmetic).
        let mut estimate = worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE;
        for b in &blocks {
            estimate += block_wire_size(b).unwrap() + content_entry_size(b);
        }

        // Actual populated DetailedMomentum.
        let real_m = Momentum {
            version: 2,
            chain_identifier: 1,
            hash: hash_prefix(&[1, 2, 3]),
            previous_hash: hash_prefix(&[4, 5, 6]),
            height: 14419042,
            timestamp_unix: 1728867600,
            content: MomentumContent(content),
            changes_hash: hash_prefix(&[7, 8, 9]),
            public_key: vec![0u8; 32],
            signature: vec![0u8; 64],
            next_fusion_price: 1000000,
            next_work_price: 500000,
            ..Default::default()
        };
        let dm = DetailedMomentum::new(real_m, blocks);
        let enc_dm = encode_detailed_momentum(&dm).expect("RLP encode DetailedMomentum");

        assert!(
            estimate >= enc_dm.len(),
            "N={n}: estimate ({estimate}) < actual ({}): envelope does not cover populated momentum (undercount {} bytes)",
            enc_dm.len(),
            enc_dm.len() - estimate
        );
    }
}

// Verifies that blocks just below the budget are admitted and blocks just above are rejected.
#[test]
fn test_content_byte_budget_boundary_at_budget() {
    let mut cs = new_test_content_selector();
    let addr = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    let baseline = worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE;

    let mut fit_size = 0usize;
    let mut over_size = MAX_DETAILED_MOMENTUM_WIRE_SIZE;
    while over_size - fit_size > 1 {
        let mid = (fit_size + over_size) / 2;
        let mut probe = AccountBlock {
            version: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 1,
            address: addr,
            data: vec![0u8; mid],
            fused_plasma: 21000,
            base_plasma: 21000,
            total_plasma: 21000,
            ..Default::default()
        };
        probe.hash = probe.compute_hash();
        let entry_size = content_entry_size(&probe);
        if baseline + block_wire_size(&probe).unwrap() + entry_size
            <= MAX_DETAILED_MOMENTUM_WIRE_SIZE
        {
            fit_size = mid;
        } else {
            over_size = mid;
        }
    }

    // Just below budget: should be admitted.
    let mut fit_block = AccountBlock {
        version: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        address: addr,
        data: vec![0u8; fit_size],
        fused_plasma: 21000,
        base_plasma: 21000,
        total_plasma: 21000,
        ..Default::default()
    };
    fit_block.hash = fit_block.compute_hash();
    let fit_result = cs.content(&[fit_block]);
    assert_eq!(
        fit_result.len(),
        1,
        "block just below budget was rejected (data={fit_size}, budget={MAX_DETAILED_MOMENTUM_WIRE_SIZE})"
    );

    // Just above budget: should be rejected.
    let mut over_block = AccountBlock {
        version: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        address: addr,
        data: vec![0u8; over_size],
        fused_plasma: 21000,
        base_plasma: 21000,
        total_plasma: 21000,
        ..Default::default()
    };
    over_block.hash = over_block.compute_hash();
    let over_result = cs.content(&[over_block]);
    assert_eq!(
        over_result.len(),
        0,
        "block just above budget was admitted (data={over_size}, budget={MAX_DETAILED_MOMENTUM_WIRE_SIZE})"
    );
}

// Verifies that a block whose RLP encoding fails is rejected rather than treated as zero-size.
#[test]
fn test_content_byte_budget_unencodable_block_rejected() {
    let mut cs = new_test_content_selector();
    let addr = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    // A block with a negative Amount causes RLP encoding to fail.
    let mut bad_block = AccountBlock {
        version: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        height: 1,
        address: addr,
        data: vec![0u8; 100],
        amount: WireInt::from(-1i64),
        fused_plasma: 21000,
        base_plasma: 21000,
        total_plasma: 21000,
        ..Default::default()
    };
    bad_block.hash = bad_block.compute_hash();

    assert!(
        block_wire_size(&bad_block).is_none(),
        "expected encoding failure for negative Amount"
    );

    let result = cs.content(&[bad_block]);
    assert_eq!(
        result.len(),
        0,
        "unencodable block was admitted to the momentum"
    );
}
