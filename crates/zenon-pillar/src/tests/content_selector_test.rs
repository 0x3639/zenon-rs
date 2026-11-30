//! Port of Go `pillar/content_selector_test.go`.

use zenon_abi::definition::PlasmaVariables;
use zenon_common::types::{
    Address, ACCELERATOR_CONTRACT, PILLAR_CONTRACT, PLASMA_CONTRACT, SENTINEL_CONTRACT,
};
use zenon_nom::{
    AccountBlock, Momentum, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_SEND,
};
use zenon_pow::DynamicPlasma;

use crate::content_selector::new_momentum_content_selector;

fn block_refs(blocks: &[AccountBlock]) -> Vec<&AccountBlock> {
    blocks.iter().collect()
}

#[test]
fn test_content_filter_blocks_to_commit() {
    let config = PlasmaVariables {
        max_base_plasma_in_momentum: 21000 * 5,
        ..Default::default()
    };
    let previous_momentum = Momentum {
        next_fusion_price: 1000,
        next_work_price: 1000,
        version: 2,
        ..Default::default()
    };
    let cs = new_momentum_content_selector(DynamicPlasma::new(&previous_momentum, config));

    let blocks1 = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
        AccountBlock {
            height: 3,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
        AccountBlock {
            height: 4,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
        AccountBlock {
            height: 5,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
        AccountBlock {
            height: 6,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
    ];
    assert_eq!(cs.filter_blocks_to_commit(&block_refs(&blocks1)).len(), 5);

    let blocks2 = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 31500,
            fused_plasma: 31500,
            ..Default::default()
        },
        AccountBlock {
            height: 3,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
        AccountBlock {
            height: 4,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
        AccountBlock {
            height: 5,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            ..Default::default()
        },
    ];
    assert_eq!(cs.filter_blocks_to_commit(&block_refs(&blocks2)).len(), 4);

    let blocks3 = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            ..Default::default()
        },
    ];
    assert_eq!(cs.filter_blocks_to_commit(&block_refs(&blocks3)).len(), 2);

    let blocks4 = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            ..Default::default()
        },
        AccountBlock {
            height: 3,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: PILLAR_CONTRACT,
            ..Default::default()
        },
    ];
    assert_eq!(cs.filter_blocks_to_commit(&block_refs(&blocks4)).len(), 0);
}

#[test]
fn test_content_filter_blocks_to_commit_skips_descendants_of_skipped_ancestor() {
    let address1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    let config = PlasmaVariables {
        max_base_plasma_in_momentum: 21000 * 5,
        ..Default::default()
    };
    let previous_momentum = Momentum {
        next_fusion_price: 1000,
        next_work_price: 1000,
        version: 2,
        ..Default::default()
    };
    let cs = new_momentum_content_selector(DynamicPlasma::new(&previous_momentum, config));

    let blocks = vec![
        // Ancestor is underpriced and gets skipped.
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 0,
            difficulty: 0,
            address: address1,
            ..Default::default()
        },
        // Descendant is properly priced and would pass on its own, but must also be
        // skipped so the committed blocks don't have a gap in address1's chain.
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: address1,
            ..Default::default()
        },
    ];
    let to_commit = cs.filter_blocks_to_commit(&block_refs(&blocks));
    assert_eq!(to_commit.len(), 0);
}

// When an oversized contract batch spanning multiple addresses is dropped,
// every address in that batch must be marked skipped, not just the
// terminating block's address - otherwise a later, smaller batch for one of
// the dropped addresses could commit while earlier heights from the same
// drop are missing.
#[test]
fn test_content_filter_blocks_to_commit_dropped_contract_batch_skips_all_addresses() {
    let config = PlasmaVariables {
        // MaxContractBlocksInMomentum() == 105000 / EmbeddedSimplePlasma(52500) == 2
        max_base_plasma_in_momentum: 105000,
        ..Default::default()
    };
    let previous_momentum = Momentum {
        next_fusion_price: 1000,
        next_work_price: 1000,
        version: 2,
        ..Default::default()
    };
    let cs = new_momentum_content_selector(DynamicPlasma::new(&previous_momentum, config));

    let blocks = vec![
        // Batch of 3 embedded blocks spanning two addresses exceeds the
        // limit of 2 and is dropped in its entirety.
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            ..Default::default()
        },
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: SENTINEL_CONTRACT,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_CONTRACT_RECEIVE,
            address: SENTINEL_CONTRACT,
            ..Default::default()
        },
        // A later, smaller batch for one of the dropped addresses would fit
        // within the limit on its own, but must still be skipped since an
        // earlier height for that address was already dropped.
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
fn test_content_sort_blocks_by_priority() {
    let address1 = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let address2 = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");
    let address3 = Address::parse_panic("z1qqdt06lnwz57x38rwlyutcx5wgrtl0ynkfe3kv");
    let address4 = Address::parse_panic("z1qr4pexnnfaexqqz8nscjjcsajy5hdqfkgadvwx");

    let previous_momentum = Momentum {
        next_fusion_price: 1000,
        next_work_price: 1000,
        version: 2,
        ..Default::default()
    };
    let cs = new_momentum_content_selector(DynamicPlasma::new(
        &previous_momentum,
        PlasmaVariables::default(),
    ));

    let sort_owned = |blocks: Vec<AccountBlock>| -> Vec<AccountBlock> {
        cs.sort_blocks_by_priority(&blocks)
            .into_iter()
            .cloned()
            .collect()
    };

    // Contract blocks
    let contract_blocks = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PILLAR_CONTRACT,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: SENTINEL_CONTRACT,
            ..Default::default()
        },
        AccountBlock {
            height: 3,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: ACCELERATOR_CONTRACT,
            ..Default::default()
        },
        AccountBlock {
            height: 4,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            address: PLASMA_CONTRACT,
            ..Default::default()
        },
    ];
    assert_eq!(sort_owned(contract_blocks.clone()), contract_blocks);

    // Contract and user blocks
    assert_eq!(
        sort_owned(vec![
            AccountBlock {
                height: 1,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PILLAR_CONTRACT,
                ..Default::default()
            },
            AccountBlock {
                height: 2,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21000,
                address: address1,
                ..Default::default()
            },
            AccountBlock {
                height: 3,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PILLAR_CONTRACT,
                ..Default::default()
            },
            AccountBlock {
                height: 4,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PILLAR_CONTRACT,
                ..Default::default()
            },
        ]),
        vec![
            AccountBlock {
                height: 1,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PILLAR_CONTRACT,
                ..Default::default()
            },
            AccountBlock {
                height: 3,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PILLAR_CONTRACT,
                ..Default::default()
            },
            AccountBlock {
                height: 4,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                address: PILLAR_CONTRACT,
                ..Default::default()
            },
            AccountBlock {
                height: 2,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21000,
                address: address1,
                ..Default::default()
            },
        ]
    );

    // User blocks: same address
    let same_addr = vec![
        AccountBlock {
            height: 1,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: address1,
            ..Default::default()
        },
        AccountBlock {
            height: 2,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 31500,
            address: address1,
            ..Default::default()
        },
        AccountBlock {
            height: 3,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 42000,
            address: address1,
            ..Default::default()
        },
        AccountBlock {
            height: 4,
            block_type: BLOCK_TYPE_USER_SEND,
            base_plasma: 21000,
            fused_plasma: 21000,
            address: address2,
            ..Default::default()
        },
    ];
    assert_eq!(sort_owned(same_addr.clone()), same_addr);

    // User blocks: plasma amount
    assert_eq!(
        sort_owned(vec![
            AccountBlock {
                height: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21000,
                address: address1,
                ..Default::default()
            },
            AccountBlock {
                height: 2,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21000,
                address: address2,
                ..Default::default()
            },
            AccountBlock {
                height: 3,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21002,
                address: address3,
                ..Default::default()
            },
            AccountBlock {
                height: 4,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21001,
                address: address4,
                ..Default::default()
            },
        ]),
        vec![
            AccountBlock {
                height: 3,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21002,
                address: address3,
                ..Default::default()
            },
            AccountBlock {
                height: 4,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21001,
                address: address4,
                ..Default::default()
            },
            AccountBlock {
                height: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21000,
                address: address1,
                ..Default::default()
            },
            AccountBlock {
                height: 2,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21000,
                address: address2,
                ..Default::default()
            },
        ]
    );
}

// A cheap low-height block and an expensive high-height block from the
// same address must never be separated by a third address' block priced
// between them.
#[test]
fn test_content_sort_blocks_by_priority_no_gap_across_third_address() {
    let address_x = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let address_y = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");

    let previous_momentum = Momentum {
        next_fusion_price: 1000,
        next_work_price: 1000,
        version: 2,
        ..Default::default()
    };
    let cs = new_momentum_content_selector(DynamicPlasma::new(
        &previous_momentum,
        PlasmaVariables::default(),
    ));

    let x1 = AccountBlock {
        height: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        base_plasma: 21000,
        fused_plasma: 21000,
        address: address_x,
        ..Default::default()
    };
    let x2 = AccountBlock {
        height: 2,
        block_type: BLOCK_TYPE_USER_SEND,
        base_plasma: 21000,
        fused_plasma: 21002,
        address: address_x,
        ..Default::default()
    };
    let y = AccountBlock {
        height: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        base_plasma: 21000,
        fused_plasma: 21001,
        address: address_y,
        ..Default::default()
    };

    let input = vec![x2.clone(), y, x1.clone()];
    let sorted = cs.sort_blocks_by_priority(&input);

    let index_of = |target: &AccountBlock| -> usize {
        sorted
            .iter()
            .position(|b| **b == *target)
            .unwrap_or_else(|| {
                panic!(
                    "block at height {} for {} missing from sorted output",
                    target.height, target.address
                )
            })
    };
    assert!(index_of(&x1) < index_of(&x2));
}

// A block outranks another address' block on its own price, while its own
// ancestors still precede it.
#[test]
fn test_content_sort_blocks_by_priority_premium_head_does_not_escort_floor_priced_tail() {
    let address_x = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
    let address_y = Address::parse_panic("z1qqfmjdays57w488sta69ykc2ey7r6d0q9wdvtj");

    let previous_momentum = Momentum {
        next_fusion_price: 1000,
        next_work_price: 1000,
        version: 2,
        ..Default::default()
    };
    let cs = new_momentum_content_selector(DynamicPlasma::new(
        &previous_momentum,
        PlasmaVariables::default(),
    ));

    let x1 = AccountBlock {
        height: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        base_plasma: 21000,
        fused_plasma: 42000,
        address: address_x,
        ..Default::default()
    };
    let x2 = AccountBlock {
        height: 2,
        block_type: BLOCK_TYPE_USER_SEND,
        base_plasma: 21000,
        fused_plasma: 21000,
        address: address_x,
        ..Default::default()
    };
    let x3 = AccountBlock {
        height: 3,
        block_type: BLOCK_TYPE_USER_SEND,
        base_plasma: 21000,
        fused_plasma: 21000,
        address: address_x,
        ..Default::default()
    };
    let y = AccountBlock {
        height: 1,
        block_type: BLOCK_TYPE_USER_SEND,
        base_plasma: 21000,
        fused_plasma: 31500,
        address: address_y,
        ..Default::default()
    };

    let input = vec![x1.clone(), x2.clone(), x3.clone(), y.clone()];
    let got: Vec<AccountBlock> = cs
        .sort_blocks_by_priority(&input)
        .into_iter()
        .cloned()
        .collect();
    assert_eq!(got, vec![x1, y, x2, x3]);
}
