//! Port of Go `pillar/content_selector_byte_budget_test.go`.

use alloy_rlp::Encodable;
use zenon_abi::definition::PlasmaVariables;
use zenon_common::types::{Address, Hash, PILLAR_CONTRACT, STAKE_CONTRACT};
use zenon_nom::{
    encode_account_block, encode_detailed_momentum, AccountBlock, DescendantBlocks,
    DetailedMomentum, Momentum, MomentumContent, BLOCK_TYPE_CONTRACT_RECEIVE,
    BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_SEND,
};
use zenon_pow::DynamicPlasma;
use zenon_protocol::MAX_DETAILED_MOMENTUM_WIRE_SIZE;

use crate::content_selector::{
    block_wire_size, content_entry_size, new_momentum_content_selector, worst_case_momentum_header,
    worst_case_momentum_header_size, ContentSelector, MomentumContentSelector,
    LIST_PREFIX_ALLOWANCE,
};

fn new_test_content_selector() -> MomentumContentSelector {
    let config = PlasmaVariables {
        max_base_plasma_in_momentum: 21000 * 10000, // very high: plasma is not the constraint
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

fn block_refs(blocks: &[AccountBlock]) -> Vec<&AccountBlock> {
    blocks.iter().collect()
}

fn hash_byte0(b: u8) -> Hash {
    let mut h = [0u8; 32];
    h[0] = b;
    Hash(h)
}

#[test]
fn test_content_byte_budget_skips_oversized_block() {
    let cs = new_test_content_selector();
    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let addr2 = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");

    let big_data = vec![0u8; MAX_DETAILED_MOMENTUM_WIRE_SIZE];
    let blocks = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr1,
            data: big_data,
            ..Default::default()
        },
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr2,
            ..Default::default()
        },
    ];
    let to_commit = cs.filter_blocks_to_commit(&block_refs(&blocks));
    assert_eq!(to_commit.len(), 1);
    assert_eq!(to_commit[0].address, addr2);
}

#[test]
fn test_content_byte_budget_skips_child_of_oversized_ancestor() {
    let cs = new_test_content_selector();
    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    let big_data = vec![0u8; MAX_DETAILED_MOMENTUM_WIRE_SIZE];
    let blocks = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr1,
            data: big_data,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr1,
            ..Default::default()
        },
    ];
    let to_commit = cs.filter_blocks_to_commit(&block_refs(&blocks));
    assert_eq!(to_commit.len(), 0);
}

#[test]
fn test_content_byte_budget_drops_oversized_contract_batch() {
    let cs = new_test_content_selector();
    let big_data = vec![0u8; MAX_DETAILED_MOMENTUM_WIRE_SIZE];
    let blocks = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            data: big_data,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            ..Default::default()
        },
    ];
    let to_commit = cs.filter_blocks_to_commit(&block_refs(&blocks));
    assert_eq!(to_commit.len(), 0);
}

#[test]
fn test_content_byte_budget_allows_blocks_within_budget() {
    let cs = new_test_content_selector();
    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let addr2 = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");

    let data = vec![0u8; 1024];
    let mut blocks = Vec::with_capacity(100);
    for i in 1..=50u64 {
        blocks.push(AccountBlock {
            height: i,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr1,
            data: data.clone(),
            ..Default::default()
        });
    }
    for i in 1..=50u64 {
        blocks.push(AccountBlock {
            height: i,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr2,
            data: data.clone(),
            ..Default::default()
        });
    }
    let to_commit = cs.filter_blocks_to_commit(&block_refs(&blocks));
    assert_eq!(to_commit.len(), 100);
}

#[test]
fn test_content_byte_budget_cumulative_user_blocks() {
    let cs = new_test_content_selector();
    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let addr2 = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");
    let addr3 = Address::from_bytes(&[
        0x02, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
        0x10, 0x11, 0x12, 0x13, 0x14,
    ])
    .expect("BytesToAddress");

    let data_size = 3 * 1024 * 1024;
    let blocks = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr1,
            data: vec![0u8; data_size],
            ..Default::default()
        },
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr2,
            data: vec![0u8; data_size],
            ..Default::default()
        },
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: addr3,
            data: vec![0u8; data_size],
            ..Default::default()
        },
    ];

    let to_commit: Vec<AccountBlock> = cs
        .filter_blocks_to_commit(&block_refs(&blocks))
        .into_iter()
        .cloned()
        .collect();
    assert_eq!(to_commit.len(), 2);

    let dm = DetailedMomentum::new(
        Momentum {
            version: 2,
            content: MomentumContent::empty(),
            ..Default::default()
        },
        to_commit,
    );
    let encoded = encode_detailed_momentum(&dm).expect("RLP encode failed");
    assert!(
        encoded.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "selected DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE}",
        encoded.len()
    );
}

#[test]
fn test_content_byte_budget_cumulative_contract_batches() {
    let cs = new_test_content_selector();
    let data_size = 3 * 1024 * 1024 / 2; // 1.5 MiB per block

    let blocks = vec![
        // Batch 1
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            data: vec![0u8; data_size],
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            data: vec![0u8; data_size],
            ..Default::default()
        },
        // Batch 2
        AccountBlock {
            height: 3,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            data: vec![0u8; data_size],
            ..Default::default()
        },
        AccountBlock {
            height: 4,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            data: vec![0u8; data_size],
            ..Default::default()
        },
        // Batch 3
        AccountBlock {
            height: 5,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            data: vec![0u8; data_size],
            ..Default::default()
        },
        AccountBlock {
            height: 6,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            data: vec![0u8; data_size],
            ..Default::default()
        },
    ];

    let to_commit: Vec<AccountBlock> = cs
        .filter_blocks_to_commit(&block_refs(&blocks))
        .into_iter()
        .cloned()
        .collect();
    assert_eq!(to_commit.len(), 4);

    let dm = DetailedMomentum::new(
        Momentum {
            version: 2,
            content: MomentumContent::empty(),
            ..Default::default()
        },
        to_commit,
    );
    let encoded = encode_detailed_momentum(&dm).expect("RLP encode failed");
    assert!(
        encoded.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "selected DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE}",
        encoded.len()
    );
}

#[test]
fn test_content_byte_budget_oversized_non_data_field() {
    let cs = new_test_content_selector();
    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    let big_key = vec![0u8; 9 * 1024 * 1024];
    let block = AccountBlock {
        height: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        address: addr1,
        data: vec![0u8; 100],
        descendant_blocks: DescendantBlocks(vec![AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_USER_SEND,
            address: addr1,
            public_key: big_key,
            data: vec![0u8; 100],
            ..Default::default()
        }]),
        ..Default::default()
    };

    let encoded = encode_account_block(&block).expect("RLP encode block");
    assert!(
        encoded.len() > MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "test setup: block RLP {} should exceed budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE}",
        encoded.len()
    );

    let to_commit = cs.filter_blocks_to_commit(&[&block]);
    assert_eq!(to_commit.len(), 0);
}

#[test]
fn test_content_byte_budget_signed_momentum_boundary() {
    let cs = new_test_content_selector();

    const NUM_BLOCKS: usize = 2000;
    const BLOCK_HEIGHT: u64 = 1 << 30;

    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let addr2 = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");

    let mut blocks = Vec::with_capacity(NUM_BLOCKS);
    for i in 0..NUM_BLOCKS {
        let addr = if i % 2 == 1 { addr2 } else { addr1 };
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            height: BLOCK_HEIGHT + i as u64,
            address: addr,
            data: vec![0u8; 100],
            fused_plasma: 21000,
            base_plasma: 21000,
            total_plasma: 21000,
            ..Default::default()
        };
        b.hash = b.compute_hash();
        blocks.push(b);
    }

    let to_commit: Vec<AccountBlock> = cs
        .filter_blocks_to_commit(&block_refs(&blocks))
        .into_iter()
        .cloned()
        .collect();
    let content = MomentumContent::new(&to_commit);
    let momentum = Momentum {
        version: 2,
        chain_identifier: 1,
        hash: hash_byte0(0x01),
        previous_hash: hash_byte0(0x02),
        height: 14419042,
        timestamp_unix: 1728867600,
        content,
        changes_hash: hash_byte0(0x03),
        public_key: vec![0u8; 32],
        signature: vec![0u8; 64],
        next_fusion_price: 1000000,
        next_work_price: 500000,
        ..Default::default()
    };
    let dm = DetailedMomentum::new(momentum, to_commit);
    let encoded = encode_detailed_momentum(&dm).expect("RLP encode failed");
    assert!(
        encoded.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "signed momentum DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE}",
        encoded.len()
    );
}

#[test]
fn test_content_byte_budget_max_width_final_encoding() {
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
        if baseline + block_wire_size(&probe).unwrap() + content_entry_size(&probe)
            <= MAX_DETAILED_MOMENTUM_WIRE_SIZE
        {
            fit_size = mid;
        } else {
            over_size = mid;
        }
    }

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

    let to_commit = cs.content(&[fit_block]);
    assert_eq!(
        to_commit.len(),
        1,
        "selector rejected block at fitSize={fit_size} (budget={MAX_DETAILED_MOMENTUM_WIRE_SIZE})"
    );

    let mut worst_mom = worst_case_momentum_header();
    worst_mom.content = MomentumContent::new(&to_commit);
    let dm = DetailedMomentum::new(worst_mom.clone(), to_commit);
    let encoded = encode_detailed_momentum(&dm).expect("RLP encode failed");
    assert!(
        encoded.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "max-width DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE} (allowance={LIST_PREFIX_ALLOWANCE}, data={fit_size})",
        encoded.len()
    );

    // Descendant-batch case: a contract send with a descendant receive.
    let mut contract_send = AccountBlock {
        version: 1,
        block_type: BLOCK_TYPE_CONTRACT_SEND,
        height: 1,
        address: PILLAR_CONTRACT,
        data: vec![0u8; fit_size / 2],
        ..Default::default()
    };
    contract_send.hash = contract_send.compute_hash();
    let mut contract_recv = AccountBlock {
        version: 1,
        block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
        height: 2,
        address: PILLAR_CONTRACT,
        data: vec![0u8; fit_size / 2],
        descendant_blocks: DescendantBlocks(vec![AccountBlock {
            version: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            height: 3,
            address: addr,
            data: vec![0u8; 100],
            ..Default::default()
        }]),
        ..Default::default()
    };
    contract_recv.hash = contract_recv.compute_hash();

    let to_commit2 = cs.content(&[contract_send, contract_recv]);
    if !to_commit2.is_empty() {
        let mut worst_mom2 = worst_mom;
        worst_mom2.content = MomentumContent::new(&to_commit2);
        let dm2 = DetailedMomentum::new(worst_mom2, to_commit2);
        let encoded2 = encode_detailed_momentum(&dm2).expect("RLP encode descendant batch");
        assert!(
            encoded2.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
            "descendant-batch DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE}",
            encoded2.len()
        );
    }
}

#[test]
fn test_content_byte_budget_many_headers_near_budget() {
    let mut cs = new_test_content_selector();

    const NUM_BLOCKS: usize = 1150;
    const BLOCK_HEIGHT: u64 = 1 << 30;

    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let addr2 = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");

    let baseline = worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE;
    let per_block_budget = (MAX_DETAILED_MOMENTUM_WIRE_SIZE - baseline) / NUM_BLOCKS;
    let data_size = per_block_budget - 200;
    assert!(
        data_size >= 100,
        "test setup: data_size {data_size} too small"
    );

    let mut blocks = Vec::with_capacity(NUM_BLOCKS);
    for i in 0..NUM_BLOCKS {
        let addr = if i % 2 == 1 { addr2 } else { addr1 };
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            height: BLOCK_HEIGHT + i as u64,
            address: addr,
            data: vec![0u8; data_size],
            fused_plasma: 21000,
            base_plasma: 21000,
            total_plasma: 21000,
            ..Default::default()
        };
        b.hash = b.compute_hash();
        blocks.push(b);
    }

    let to_commit = cs.content(&blocks);
    assert!(
        to_commit.len() >= 1000,
        "selector admitted only {} blocks, want at least 1000",
        to_commit.len()
    );

    let mut worst_mom = worst_case_momentum_header();
    worst_mom.content = MomentumContent::new(&to_commit);
    let dm = DetailedMomentum::new(worst_mom, to_commit.clone());
    let encoded = encode_detailed_momentum(&dm).expect("RLP encode failed");
    assert!(
        encoded.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "many-headers DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE}",
        encoded.len()
    );

    // Positive admission control: a probe block sized to push the total over the budget MUST be rejected.
    let mut probe = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        height: BLOCK_HEIGHT + NUM_BLOCKS as u64,
        address: addr1,
        data: vec![0u8; MAX_DETAILED_MOMENTUM_WIRE_SIZE],
        fused_plasma: 21000,
        base_plasma: 21000,
        total_plasma: 21000,
        ..Default::default()
    };
    probe.hash = probe.compute_hash();

    let mut all_blocks = blocks.clone();
    all_blocks.push(probe.clone());
    let to_commit2 = cs.content(&all_blocks);

    assert!(
        !to_commit2.iter().any(|b| b.hash == probe.hash),
        "probe block (sized to exceed budget) was admitted by the selector"
    );
    assert_eq!(
        to_commit2.len(),
        to_commit.len(),
        "admission count changed after adding probe"
    );
}

#[test]
fn test_content_byte_budget_contract_batch_admission() {
    let mut cs = new_test_content_selector();
    let user_addr = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    let baseline = worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE;

    let make_batch = |contract: Address, data_len: usize| -> (AccountBlock, AccountBlock) {
        let mut send = AccountBlock {
            version: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            height: 1,
            address: contract,
            data: vec![0u8; data_len],
            ..Default::default()
        };
        send.hash = send.compute_hash();
        let mut recv = AccountBlock {
            version: 1,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            height: 2,
            address: contract,
            data: vec![0u8; data_len],
            descendant_blocks: DescendantBlocks(vec![AccountBlock {
                version: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                height: 3,
                address: user_addr,
                data: vec![0u8; 100],
                ..Default::default()
            }]),
            ..Default::default()
        };
        recv.hash = recv.compute_hash();
        (send, recv)
    };

    let mut fit_size = 0usize;
    let mut over_size = MAX_DETAILED_MOMENTUM_WIRE_SIZE;
    while over_size - fit_size > 1 {
        let mid = (fit_size + over_size) / 2;
        let (send, recv) = make_batch(PILLAR_CONTRACT, mid);
        let batch_size = block_wire_size(&send).unwrap()
            + content_entry_size(&send)
            + block_wire_size(&recv).unwrap()
            + content_entry_size(&recv);
        if baseline + batch_size <= MAX_DETAILED_MOMENTUM_WIRE_SIZE {
            fit_size = mid;
        } else {
            over_size = mid;
        }
    }

    // Admitted case: batch at fit_size should be committed in full.
    let (send_ok, recv_ok) = make_batch(PILLAR_CONTRACT, fit_size);
    let to_commit = cs.content(&[send_ok, recv_ok]);
    assert_eq!(
        to_commit.len(),
        2,
        "admitted case: selector committed {} blocks, want 2",
        to_commit.len()
    );
    let found_descendant = to_commit.iter().any(|b| {
        b.descendant_blocks
            .iter()
            .any(|d| d.height == 3 && d.address == user_addr)
    });
    assert!(
        found_descendant,
        "admitted case: descendant block not found in committed output"
    );

    let mut worst_mom = worst_case_momentum_header();
    worst_mom.content = MomentumContent::new(&to_commit);
    let encoded = encode_detailed_momentum(&DetailedMomentum::new(worst_mom, to_commit))
        .expect("RLP encode failed");
    assert!(
        encoded.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "descendant-batch DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE}",
        encoded.len()
    );

    // Rejected case: batch at over_size must be rejected entirely.
    let (send_over, recv_over) = make_batch(PILLAR_CONTRACT, over_size);
    let to_commit_over = cs.content(&[send_over, recv_over]);
    assert_eq!(
        to_commit_over.len(),
        0,
        "rejected case: selector committed {} blocks from an over-budget batch, want 0",
        to_commit_over.len()
    );

    // Two-batch cumulative case at halfFit each: both fit.
    let half_fit = fit_size / 2;
    let (send_a, recv_a) = make_batch(PILLAR_CONTRACT, half_fit);
    let (send_b, recv_b) = make_batch(STAKE_CONTRACT, half_fit);
    let to_commit_two = cs.content(&[send_a, recv_a, send_b, recv_b]);
    assert!(
        !to_commit_two.is_empty(),
        "two-batch cumulative: selector rejected all blocks"
    );
    let mut worst_mom_two = worst_case_momentum_header();
    worst_mom_two.content = MomentumContent::new(&to_commit_two);
    let encoded_two =
        encode_detailed_momentum(&DetailedMomentum::new(worst_mom_two, to_commit_two))
            .expect("RLP encode two-batch");
    assert!(
        encoded_two.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "two-batch DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE}",
        encoded_two.len()
    );

    // Discriminating case: two batches at fit_size each; only batch C (PillarContract) fits.
    let (send_c, recv_c) = make_batch(PILLAR_CONTRACT, fit_size);
    let (send_d, recv_d) = make_batch(STAKE_CONTRACT, fit_size);
    let to_commit_cd = cs.content(&[send_c, recv_c, send_d, recv_d]);
    assert!(
        to_commit_cd.len() <= 2,
        "two-full-batch: selector committed {} blocks, want at most 2 (batch C only)",
        to_commit_cd.len()
    );
    assert!(
        !to_commit_cd.iter().any(|b| b.address == STAKE_CONTRACT),
        "two-full-batch: StakeContract block was admitted despite budget consumed by PillarContract"
    );
}

#[test]
fn test_content_byte_budget_list_prefix_allowance_crossing() {
    let mut cs = new_test_content_selector();
    let addr1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let addr2 = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");

    const NUM_HEADERS: usize = 1131;
    const BLOCK_DATA_SIZE: usize = 7000;
    const BLOCK_HEIGHT: u64 = 127;

    let mut blocks = Vec::with_capacity(NUM_HEADERS + 1);
    for i in 0..NUM_HEADERS {
        let addr = if i % 2 == 1 { addr2 } else { addr1 };
        let mut b = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            height: BLOCK_HEIGHT,
            address: addr,
            data: vec![0u8; BLOCK_DATA_SIZE],
            fused_plasma: 21000,
            base_plasma: 21000,
            total_plasma: 21000,
            ..Default::default()
        };
        b.hash = b.compute_hash();
        blocks.push(b);
    }

    // Verify the Content list payload crosses the 65,536-byte boundary.
    let content_payload: usize = blocks.iter().map(|b| b.header().length()).sum();
    assert!(
        content_payload > 65536,
        "test setup: Content payload {content_payload} does not cross 65,536"
    );

    let baseline = worst_case_momentum_header_size() + LIST_PREFIX_ALLOWANCE;
    let mut estimate = baseline;
    for b in &blocks {
        estimate += block_wire_size(b).unwrap() + content_entry_size(b);
    }
    let remaining = MAX_DETAILED_MOMENTUM_WIRE_SIZE - estimate;

    // Binary-search for the largest filler Data size the selector admits.
    let mut fit_size = 0usize;
    let mut over_size = remaining;
    while over_size - fit_size > 1 {
        let mid = (fit_size + over_size) / 2;
        let mut probe = AccountBlock {
            version: 1,
            chain_identifier: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            height: BLOCK_HEIGHT,
            address: addr1,
            data: vec![0u8; mid],
            fused_plasma: 21000,
            base_plasma: 21000,
            total_plasma: 21000,
            ..Default::default()
        };
        probe.hash = probe.compute_hash();
        let cost = block_wire_size(&probe).unwrap() + content_entry_size(&probe);
        if cost <= remaining {
            fit_size = mid;
        } else {
            over_size = mid;
        }
    }

    let addr3 = Address::from_bytes(&[
        0x03, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
        0x10, 0x11, 0x12, 0x13, 0x14,
    ])
    .expect("BytesToAddress");
    let mut filler = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        height: BLOCK_HEIGHT,
        address: addr3,
        data: vec![0u8; fit_size],
        fused_plasma: 21000,
        base_plasma: 21000,
        total_plasma: 21000,
        ..Default::default()
    };
    filler.hash = filler.compute_hash();

    let mut all_blocks = blocks.clone();
    all_blocks.push(filler);
    let to_commit = cs.content(&all_blocks);
    assert_eq!(
        to_commit.len(),
        all_blocks.len(),
        "selector admitted {} of {} blocks; want all admitted at the boundary",
        to_commit.len(),
        all_blocks.len()
    );

    let mut worst_mom = worst_case_momentum_header();
    worst_mom.content = MomentumContent::new(&to_commit);
    let encoded = encode_detailed_momentum(&DetailedMomentum::new(worst_mom, to_commit))
        .expect("RLP encode failed");
    assert!(
        encoded.len() <= MAX_DETAILED_MOMENTUM_WIRE_SIZE,
        "DetailedMomentum RLP size {} exceeds budget {MAX_DETAILED_MOMENTUM_WIRE_SIZE} by {} bytes",
        encoded.len(),
        encoded.len() - MAX_DETAILED_MOMENTUM_WIRE_SIZE
    );

    // Positive admission control: a filler block 1 byte larger must be rejected.
    let mut probe = AccountBlock {
        version: 1,
        chain_identifier: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        height: BLOCK_HEIGHT,
        address: addr3,
        data: vec![0u8; over_size],
        fused_plasma: 21000,
        base_plasma: 21000,
        total_plasma: 21000,
        ..Default::default()
    };
    probe.hash = probe.compute_hash();

    // Control: the probe alone must be admitted.
    let to_commit_alone = cs.content(&[probe.clone()]);
    assert_eq!(
        to_commit_alone.len(),
        1,
        "control: probe alone must be admissible in isolation"
    );

    let mut probe_blocks = blocks.clone();
    probe_blocks.push(probe.clone());
    let to_commit_probe = cs.content(&probe_blocks);
    assert!(
        !to_commit_probe.iter().any(|b| b.hash == probe.hash),
        "probe block (1 byte over the admitted size) was admitted by the selector"
    );
    assert_eq!(
        to_commit_probe.len(),
        blocks.len(),
        "selector admitted {} blocks with probe, want {} (all setup blocks)",
        to_commit_probe.len(),
        blocks.len()
    );
}
