//! Port of Go `pillar/content_selector_prealloc_test.go`.

use std::mem::size_of;

use zenon_abi::definition::PlasmaVariables;
use zenon_common::types::PILLAR_CONTRACT;
use zenon_nom::{
    AccountBlock, Momentum, BLOCK_TYPE_CONTRACT_RECEIVE, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_USER_SEND,
};
use zenon_pow::DynamicPlasma;

use crate::content_selector::{new_momentum_content_selector, ContentSelector};

// Pins that the content selector's memory use follows the number of pending
// blocks, not the configured MaxBasePlasmaInMomentum. Covers:
// - a sub-OOM ceiling ((1 << 20) contract blocks = 8 MiB if preallocated by cap)
//   so a regression is caught deterministically by the 1 MiB allowance check
//   even when the OS can satisfy the allocation,
// - Go's fixed absurd ceiling (10,000,000,000 base blocks -> 4B contract blocks
//   -> ~32 GB if preallocated up front), and
// - an extreme u64::MAX / 2 ceiling.
#[test]
fn test_content_max_config_allocates_by_input_not_ceiling() {
    const ALLOWANCE: usize = 1 << 20; // 1 MiB covers any per-call bookkeeping (Go `allowance`)
    const MAX_CAP_FOR_SMALL_INPUT: usize = 64;

    let ceilings: [(&str, u64); 3] = [
        ("sub-OOM 8 MiB contract cap", (1u64 << 20) * 52_500),
        ("Go 10B base blocks ceiling", 10_000_000_000 * 21_000),
        ("extreme u64::MAX / 2 ceiling", u64::MAX / 2),
    ];

    let cases: [(&str, Vec<AccountBlock>); 3] = [
        ("no blocks", Vec::new()),
        (
            "one user block",
            vec![AccountBlock {
                height: 1,
                block_type: BLOCK_TYPE_USER_SEND,
                base_plasma: 21000,
                fused_plasma: 21000,
                ..Default::default()
            }],
        ),
        (
            "one contract batch",
            vec![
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
            ],
        ),
    ];

    let previous_momentum = Momentum {
        next_fusion_price: 1000,
        next_work_price: 1000,
        version: 2,
        ..Default::default()
    };

    for (ceiling_name, max_base_plasma) in ceilings {
        let config = PlasmaVariables {
            max_base_plasma_in_momentum: max_base_plasma,
            ..Default::default()
        };
        let mut cs = new_momentum_content_selector(DynamicPlasma::new(&previous_momentum, config));

        for (case_name, blocks) in &cases {
            // Check the public `Content` path: output capacity must scale with input, not ceiling.
            let selected = cs.content(blocks);
            assert_eq!(
                selected.len(),
                blocks.len(),
                "{ceiling_name} / {case_name}: unexpected selected count"
            );
            let output_bytes = selected
                .capacity()
                .saturating_mul(size_of::<AccountBlock>());
            assert!(
                output_bytes <= ALLOWANCE,
                "{ceiling_name} / {case_name}: output Vec allocated {output_bytes} bytes (cap={}) > allowance {ALLOWANCE}",
                selected.capacity()
            );
            assert!(
                selected.capacity() <= MAX_CAP_FOR_SMALL_INPUT,
                "{ceiling_name} / {case_name}: output Vec capacity {} exceeds {MAX_CAP_FOR_SMALL_INPUT} for {} input blocks",
                selected.capacity(),
                blocks.len()
            );

            // Check internal `filter_blocks_to_commit` buffer capacities directly so any
            // regression that preallocates `contract_batch` or `to_commit` by
            // `max_contract_blocks` fails immediately even below OOM.
            let sorted = cs.sort_blocks_by_priority(blocks);
            assert!(
                sorted.capacity() <= MAX_CAP_FOR_SMALL_INPUT,
                "{ceiling_name} / {case_name}: sorted Vec capacity {} exceeds {MAX_CAP_FOR_SMALL_INPUT}",
                sorted.capacity()
            );
            let (to_commit, contract_batch_cap) = cs.filter_blocks_to_commit_with_caps(&sorted);
            assert_eq!(to_commit.len(), blocks.len());
            let internal_bytes = to_commit
                .capacity()
                .saturating_add(contract_batch_cap)
                .saturating_mul(size_of::<&AccountBlock>());
            assert!(
                internal_bytes <= ALLOWANCE,
                "{ceiling_name} / {case_name}: internal buffers allocated {internal_bytes} bytes (to_commit cap={}, contract_batch cap={contract_batch_cap}) > allowance {ALLOWANCE}",
                to_commit.capacity()
            );
            assert!(
                contract_batch_cap <= blocks.len(),
                "{ceiling_name} / {case_name}: contract_batch capacity {contract_batch_cap} exceeded input len {}",
                blocks.len()
            );
            assert!(
                to_commit.capacity() <= MAX_CAP_FOR_SMALL_INPUT,
                "{ceiling_name} / {case_name}: to_commit capacity {} exceeded {MAX_CAP_FOR_SMALL_INPUT}",
                to_commit.capacity()
            );
        }
    }
}
