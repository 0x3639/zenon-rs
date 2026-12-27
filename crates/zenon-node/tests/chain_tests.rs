//! Cross-layer chain integration tests ported 1:1 from Go `chain/tests/` (7 files):
//! - `account_block_test.go`
//! - `account_pool_test.go`
//! - `cache_test.go`
//! - `momentum_range_test.go`
//! - `rollback_orphan_test.go`
//! - `spork_address_binding_test.go`
//! - `uncommitted_listing_rollback_test.go`

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::TOKEN_ISSUE_AMOUNT;
use zenon_abi::definition::{
    ABI_PLASMA, ABI_SPORK, ABI_TOKEN, CANCEL_FUSE_METHOD_NAME, FUSE_METHOD_NAME, ISSUE_METHOD_NAME,
    SPORK_ACTIVATE_METHOD_NAME, SPORK_CREATE_METHOD_NAME,
};
use zenon_chain::cache::get_rollback_cache_size;
use zenon_chain::{Chain, ChainError, SPORK_ADDRESS_METADATA_KEY};
use zenon_common::encoding::hex::encode_hex;
use zenon_common::errors::{expect_amount, expect_string, expect_u64, fail_if_err};
use zenon_common::fs_lock::ScratchDir;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::{ProtocolParams, SporkKind};
use zenon_common::types::{
    is_embedded_address, Address, HashHeight, PLASMA_CONTRACT, QSR_TOKEN_STANDARD, SPORK_CONTRACT,
    TOKEN_CONTRACT, ZERO_HASH, ZERO_TOKEN_STANDARD, ZNN_TOKEN_STANDARD,
};
use zenon_genesis::mock as g;
use zenon_genesis::{new_genesis_with_params, GenesisConfig};
use zenon_node::mock::{new_mock_zenon, new_mock_zenon_with_params, MockZenon, SKIP_VM_CHANGES};
use zenon_node::zenon::Zenon;
use zenon_nom::{AccountBlock, MomentumTransaction};
use zenon_store::{
    HeightLog, HeightLogConfig, MemEngine, StateBackend, StateSnapshot, StoreConfig, StoreError,
    VersionedStore, WriteBatch,
};
use zenon_vm::verifier::VerifierError;

// =============================================================================
// 1. account_block_test.go
// =============================================================================

#[test]
fn test_account_block_receive_send_confirmed_after_acknowledged() {
    let z = new_mock_zenon();
    z.insert_momentums_to(10);

    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("send block");

    // Confirmed at momentum height 11.
    z.insert_new_momentum();

    let m10 = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(10)
        .expect("m10 lookup")
        .expect("m10 present");

    let expected_err = VerifierError::AbFromBlockMissing.to_string();
    z.insert_receive_block(
        send.header(),
        Some(AccountBlock {
            address: g::USER2.address,
            from_block_hash: send.hash,
            momentum_acknowledged: m10.identifier(),
            ..AccountBlock::default()
        }),
        Some(&expected_err),
        SKIP_VM_CHANGES,
    );

    z.stop_panic();
}

// =============================================================================
// 2. account_pool_test.go
// =============================================================================

fn pack_test_token_issue() -> Vec<u8> {
    ABI_TOKEN
        .pack_method(
            ISSUE_METHOD_NAME,
            &[
                AbiValue::String("test.tok3n_na-m3".into()),
                AbiValue::String("TEST".into()),
                AbiValue::String(String::new()),
                AbiValue::BigInt(I512::from(100_i64)),
                AbiValue::BigInt(I512::from(1000_i64)),
                AbiValue::Uint8(1),
                AbiValue::Bool(true),
                AbiValue::Bool(true),
                AbiValue::Bool(false),
            ],
        )
        .expect("pack IssueToken")
}

#[test]
fn test_account_pool_get_all_uncommitted_account_blocks() {
    let z = new_mock_zenon();

    let blocks = vec![
        AccountBlock {
            address: g::USER1.address,
            ..AccountBlock::default()
        },
        AccountBlock {
            address: g::USER2.address,
            ..AccountBlock::default()
        },
        AccountBlock {
            address: g::USER3.address,
            ..AccountBlock::default()
        },
        AccountBlock {
            address: g::USER1.address,
            to_address: TOKEN_CONTRACT,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u256(TOKEN_ISSUE_AMOUNT),
            data: pack_test_token_issue(),
            ..AccountBlock::default()
        },
    ];

    for block in blocks {
        if is_embedded_address(block.to_address) {
            let _ = z.call_contract(block);
        } else {
            z.insert_send_block(block, None, SKIP_VM_CHANGES);
        }
    }

    assert_eq!(z.chain().get_all_uncommitted_account_blocks().len(), 4);

    z.insert_new_momentum(); // cements 4 sends
    z.insert_receives(); // generates contract receive + descendant
    assert_eq!(z.chain().get_all_uncommitted_account_blocks().len(), 2);

    z.insert_new_momentum();
    assert_eq!(z.chain().get_all_uncommitted_account_blocks().len(), 0);

    z.stop_panic();
}

#[test]
fn test_account_pool_rebuild() {
    let z = new_mock_zenon();

    for _ in 0..100 {
        z.insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        );
        z.insert_send_block(
            AccountBlock {
                address: g::USER2.address,
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        );
    }

    assert_eq!(z.chain().get_all_uncommitted_account_blocks().len(), 200);

    z.insert_new_momentum(); // trigger rebuild (cements up to 100 blocks)
    assert_eq!(z.chain().get_all_uncommitted_account_blocks().len(), 100);

    z.stop_panic();
}

#[test]
fn test_account_pool_priority() {
    let z = new_mock_zenon();

    let low_priority_block = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                fused_plasma: 21_000,
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("low priority block");

    let uncommitted = z.chain().get_all_uncommitted_account_blocks();
    assert_eq!(uncommitted.len(), 1);

    let mut high_priority_block = uncommitted[0].clone();
    high_priority_block.fused_plasma = 22_000;
    let inserted_high = z
        .insert_send_block(high_priority_block, None, SKIP_VM_CHANGES)
        .expect("high priority block");

    let uncommitted = z.chain().get_all_uncommitted_account_blocks();
    assert_eq!(uncommitted.len(), 1);
    expect_string(
        &uncommitted[0].hash.to_string(),
        &inserted_high.hash.to_string(),
    );

    z.insert_send_block_rejected(low_priority_block, &ChainError::BlockPriceWorse.to_string());

    let uncommitted = z.chain().get_all_uncommitted_account_blocks();
    assert_eq!(uncommitted.len(), 1);
    expect_string(
        &uncommitted[0].hash.to_string(),
        &inserted_high.hash.to_string(),
    );

    z.stop_panic();
}

#[test]
fn test_account_pool_cached_blocks_are_defensive_copies() {
    let z = new_mock_zenon();

    let mut inserted = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                fused_plasma: 21_000,
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("inserted");
    let original_hash = inserted.hash;
    let original_fused = inserted.fused_plasma;

    inserted.hash = ZERO_HASH;
    inserted.fused_plasma = 1;

    let mut uncommitted = z.chain().get_all_uncommitted_account_blocks();
    assert_eq!(uncommitted.len(), 1);
    assert_eq!(uncommitted[0].hash, original_hash);
    expect_u64(uncommitted[0].fused_plasma, original_fused);

    uncommitted[0].hash = ZERO_HASH;
    uncommitted[0].fused_plasma = 2;

    let uncommitted = z.chain().get_all_uncommitted_account_blocks();
    assert_eq!(uncommitted.len(), 1);
    assert_eq!(uncommitted[0].hash, original_hash);
    expect_u64(uncommitted[0].fused_plasma, original_fused);

    let mut by_addr = z
        .chain()
        .get_uncommitted_account_blocks_by_address(g::USER1.address);
    assert_eq!(by_addr.len(), 1);
    assert_eq!(by_addr[0].hash, original_hash);
    expect_u64(by_addr[0].fused_plasma, original_fused);

    by_addr[0].hash = ZERO_HASH;
    by_addr[0].fused_plasma = 3;

    let by_addr = z
        .chain()
        .get_uncommitted_account_blocks_by_address(g::USER1.address);
    assert_eq!(by_addr.len(), 1);
    assert_eq!(by_addr[0].hash, original_hash);
    expect_u64(by_addr[0].fused_plasma, original_fused);

    z.stop_panic();
}

#[test]
fn test_account_pool_cached_blocks_deep_copy_slice_fields() {
    let z = new_mock_zenon();

    let mut inserted = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(100_i64),
                data: vec![0x01, 0x02, 0x03],
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .expect("inserted");
    assert!(!inserted.signature.is_empty());
    assert!(!inserted.public_key.is_empty());

    let original_amount = inserted.amount.clone();
    let original_data = inserted.data.clone();
    let original_sig = inserted.signature.clone();
    let original_pub = inserted.public_key.clone();

    inserted.amount = WireInt::from(1_i64);
    inserted.data[0] ^= 0xff;
    inserted.signature[0] ^= 0xff;
    inserted.public_key[0] ^= 0xff;

    let mut uncommitted = z
        .chain()
        .get_uncommitted_account_blocks_by_address(g::USER1.address);
    assert_eq!(uncommitted.len(), 1);
    assert_eq!(uncommitted[0].amount, original_amount);
    assert_eq!(uncommitted[0].data, original_data);
    assert_eq!(uncommitted[0].signature, original_sig);
    assert_eq!(uncommitted[0].public_key, original_pub);

    uncommitted[0].amount = WireInt::from(2_i64);
    uncommitted[0].data[0] ^= 0xff;
    uncommitted[0].signature[0] ^= 0xff;
    uncommitted[0].public_key[0] ^= 0xff;

    let uncommitted = z
        .chain()
        .get_uncommitted_account_blocks_by_address(g::USER1.address);
    assert_eq!(uncommitted.len(), 1);
    assert_eq!(uncommitted[0].amount, original_amount);
    assert_eq!(uncommitted[0].data, original_data);
    assert_eq!(uncommitted[0].signature, original_sig);
    assert_eq!(uncommitted[0].public_key, original_pub);

    z.stop_panic();
}

#[test]
fn test_account_pool_cached_descendant_blocks_are_defensive_copies() {
    let z = new_mock_zenon();

    let _ = z.call_contract(AccountBlock {
        address: g::USER1.address,
        to_address: TOKEN_CONTRACT,
        token_standard: ZNN_TOKEN_STANDARD,
        amount: WireInt::from_u256(TOKEN_ISSUE_AMOUNT),
        data: pack_test_token_issue(),
        ..AccountBlock::default()
    });
    z.insert_new_momentum();
    z.insert_receives();

    let by_addr = z
        .chain()
        .get_uncommitted_account_blocks_by_address(TOKEN_CONTRACT);
    let mut parent = by_addr
        .into_iter()
        .find(|b| !b.descendant_blocks.is_empty())
        .expect("contract receive with descendant");
    let original_desc_hash = parent.descendant_blocks[0].hash;

    parent.descendant_blocks[0].hash = ZERO_HASH;

    let by_addr = z
        .chain()
        .get_uncommitted_account_blocks_by_address(TOKEN_CONTRACT);
    let found = by_addr
        .into_iter()
        .find(|b| b.hash == parent.hash)
        .expect("parent block");
    assert_eq!(found.descendant_blocks[0].hash, original_desc_hash);

    z.stop_panic();
}

// =============================================================================
// 3. cache_test.go
// =============================================================================

#[test]
fn test_cache_chain_plasma() {
    let z = new_mock_zenon();

    z.insert_send_block(
        AccountBlock {
            address: g::USER1.address,
            to_address: g::USER6.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(10 * g::ZEXP),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();

    let momentums = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentums_by_height(1, true, 2)
        .expect("momentums 1..=2");

    z.insert_send_block(
        AccountBlock {
            address: g::USER1.address,
            to_address: g::USER6.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(10 * g::ZEXP),
            momentum_acknowledged: momentums[0].identifier(),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();

    let current = z
        .chain()
        .get_frontier_cache_store()
        .unwrap()
        .get_chain_plasma(g::USER1.address)
        .expect("frontier plasma");
    expect_amount(&current, &U256::from(42_000_u64));

    let current = z
        .chain()
        .get_cache_store(momentums[1].identifier())
        .unwrap()
        .get_chain_plasma(g::USER1.address)
        .expect("m2 plasma");
    expect_amount(&current, &U256::from(21_000_u64));

    let current = z
        .chain()
        .get_cache_store(momentums[0].identifier())
        .unwrap()
        .get_chain_plasma(g::USER1.address)
        .expect("m1 plasma");
    expect_amount(&current, &U256::from(0_u64));

    z.stop_panic();
}

#[test]
fn test_cache_spork() {
    // Deterministically compute the Accelerator spork creation hash without mutating any global.
    let accel_spork_id = {
        let probe = new_mock_zenon();
        let create = probe
            .insert_send_block(
                AccountBlock {
                    address: g::SPORK.address,
                    to_address: SPORK_CONTRACT,
                    data: ABI_SPORK
                        .pack_method(
                            SPORK_CREATE_METHOD_NAME,
                            &[
                                AbiValue::String("spork-accelerator".into()),
                                AbiValue::String("activate spork for accelerator".into()),
                            ],
                        )
                        .unwrap(),
                    ..AccountBlock::default()
                },
                None,
                SKIP_VM_CHANGES,
            )
            .unwrap();
        let id = create.hash;
        probe.stop_panic();
        id
    };

    let params =
        ProtocolParams::alphanet().with_spork_override(SporkKind::Accelerator, accel_spork_id);
    let spork = params.spork_ids.accelerator;
    let z = new_mock_zenon_with_params(params);

    let create = z
        .insert_send_block(
            AccountBlock {
                address: g::SPORK.address,
                to_address: SPORK_CONTRACT,
                data: ABI_SPORK
                    .pack_method(
                        SPORK_CREATE_METHOD_NAME,
                        &[
                            AbiValue::String("spork-accelerator".into()),
                            AbiValue::String("activate spork for accelerator".into()),
                        ],
                    )
                    .unwrap(),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    assert_eq!(create.hash, accel_spork_id);
    z.insert_new_momentum();

    z.insert_send_block(
        AccountBlock {
            address: g::SPORK.address,
            to_address: SPORK_CONTRACT,
            data: ABI_SPORK
                .pack_method(SPORK_ACTIVATE_METHOD_NAME, &[AbiValue::Hash(create.hash)])
                .unwrap(),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();
    z.insert_momentums_to(20);

    let momentums = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentums_by_height(1, true, 20)
        .expect("momentums 1..=20");

    assert!(!z
        .chain()
        .get_cache_store(momentums[0].identifier())
        .unwrap()
        .is_spork_active(&spork)
        .unwrap());
    assert!(!z
        .chain()
        .get_cache_store(momentums[7].identifier())
        .unwrap()
        .is_spork_active(&spork)
        .unwrap());
    assert!(z
        .chain()
        .get_cache_store(momentums[8].identifier())
        .unwrap()
        .is_spork_active(&spork)
        .unwrap());
    assert!(z
        .chain()
        .get_cache_store(momentums[19].identifier())
        .unwrap()
        .is_spork_active(&spork)
        .unwrap());

    z.stop_panic();
}

#[test]
fn test_cache_fused_plasma() {
    let mut params = ProtocolParams::alphanet();
    params.fuse_expiration = 100;
    let z = new_mock_zenon_with_params(params);

    let fuse_send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PLASMA_CONTRACT,
                data: ABI_PLASMA
                    .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER6.address)])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(10 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    // Exact deterministic hash matching Go `cache_test.go:139`.
    assert_eq!(
        fuse_send.hash.to_string(),
        "6fce867a507bf026e4299761b6dd7fa51d288fed75716adcbd71bd6d241fc7ee"
    );

    z.insert_momentums_to(101);

    let cancel_exp = z.call_contract(AccountBlock {
        address: g::USER1.address,
        to_address: PLASMA_CONTRACT,
        data: ABI_PLASMA
            .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::Hash(fuse_send.hash)])
            .unwrap(),
        ..AccountBlock::default()
    });
    z.insert_new_momentum();
    z.insert_new_momentum();
    cancel_exp.expect_error(None);

    let mstore = z.chain().get_frontier_momentum_store().unwrap();
    let get_id = |h: u64| -> HashHeight {
        mstore
            .get_momentum_by_height(h)
            .unwrap()
            .unwrap()
            .identifier()
    };

    expect_amount(
        &z.chain()
            .get_cache_store(get_id(1))
            .unwrap()
            .get_stake_beneficial_amount(g::USER6.address)
            .unwrap(),
        &U256::from(0_u64),
    );
    expect_amount(
        &z.chain()
            .get_cache_store(get_id(3))
            .unwrap()
            .get_stake_beneficial_amount(g::USER6.address)
            .unwrap(),
        &U256::from((10 * g::ZEXP) as u64),
    );
    expect_amount(
        &z.chain()
            .get_cache_store(get_id(102))
            .unwrap()
            .get_stake_beneficial_amount(g::USER6.address)
            .unwrap(),
        &U256::from((10 * g::ZEXP) as u64),
    );
    expect_amount(
        &z.chain()
            .get_cache_store(get_id(103))
            .unwrap()
            .get_stake_beneficial_amount(g::USER6.address)
            .unwrap(),
        &U256::from(0_u64),
    );

    z.stop_panic();
}

#[test]
fn test_cache_rollback_after_prune() {
    let mut params = ProtocolParams::alphanet();
    params.fuse_expiration = 5;
    let z = new_mock_zenon_with_params(params);

    let fuse1 = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: PLASMA_CONTRACT,
                data: ABI_PLASMA
                    .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER6.address)])
                    .unwrap(),
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from(10 * g::ZEXP),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();
    z.insert_new_momentum();

    let fuse1_id = z.chain().get_frontier_cache_store().unwrap().identifier();
    let amount_after_fuse1 = z
        .chain()
        .get_cache_store(fuse1_id)
        .unwrap()
        .get_stake_beneficial_amount(g::USER6.address)
        .unwrap();
    expect_amount(&amount_after_fuse1, &U256::from((10 * g::ZEXP) as u64));

    z.insert_send_block(
        AccountBlock {
            address: g::USER1.address,
            to_address: PLASMA_CONTRACT,
            data: ABI_PLASMA
                .pack_method(FUSE_METHOD_NAME, &[AbiValue::Address(g::USER6.address)])
                .unwrap(),
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from(10 * g::ZEXP),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();
    z.insert_new_momentum();

    let fuse2_id = z.chain().get_frontier_cache_store().unwrap().identifier();
    let amount_after_fuse2 = z
        .chain()
        .get_cache_store(fuse2_id)
        .unwrap()
        .get_stake_beneficial_amount(g::USER6.address)
        .unwrap();
    expect_amount(&amount_after_fuse2, &U256::from((20 * g::ZEXP) as u64));

    z.insert_momentums_to(fuse1_id.height + 5 + 1);

    z.insert_send_block(
        AccountBlock {
            address: g::USER1.address,
            to_address: PLASMA_CONTRACT,
            data: ABI_PLASMA
                .pack_method(CANCEL_FUSE_METHOD_NAME, &[AbiValue::Hash(fuse1.hash)])
                .unwrap(),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();
    z.insert_new_momentum();

    let cancel_id = z.chain().get_frontier_cache_store().unwrap().identifier();
    let amount_after_cancel = z
        .chain()
        .get_cache_store(cancel_id)
        .unwrap()
        .get_stake_beneficial_amount(g::USER6.address)
        .unwrap();
    expect_amount(&amount_after_cancel, &U256::from((10 * g::ZEXP) as u64));

    z.insert_send_block(
        AccountBlock {
            address: g::USER6.address,
            to_address: g::USER2.address,
            token_standard: ZERO_TOKEN_STANDARD,
            amount: WireInt::from(0_i64),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum(); // prunes fuse1 and fuse2 entries

    let prune_id = z.chain().get_frontier_cache_store().unwrap().identifier();
    assert!(prune_id.height - cancel_id.height <= get_rollback_cache_size() as u64);

    // v2 coalesces NomState and the chain cache in one store: `rollback_to` rolls both back
    // atomically (within the rollback window) and `rollback_cache_to` verifies the alignment.
    let chain = z.chain();
    let insert = chain.acquire_insert("");
    let branch = fail_if_err(chain.capture_branch_above(&insert, cancel_id));
    fail_if_err(chain.rollback_to(&insert, cancel_id));
    fail_if_err(chain.rollback_cache_to(&insert, cancel_id));
    insert.unlock();

    assert_eq!(
        chain
            .get_frontier_cache_store()
            .unwrap()
            .identifier()
            .height,
        cancel_id.height
    );

    expect_amount(
        &chain
            .get_cache_store(fuse1_id)
            .unwrap()
            .get_stake_beneficial_amount(g::USER6.address)
            .unwrap(),
        &amount_after_fuse1,
    );
    expect_amount(
        &chain
            .get_cache_store(fuse2_id)
            .unwrap()
            .get_stake_beneficial_amount(g::USER6.address)
            .unwrap(),
        &amount_after_fuse2,
    );
    expect_amount(
        &chain
            .get_cache_store(cancel_id)
            .unwrap()
            .get_stake_beneficial_amount(g::USER6.address)
            .unwrap(),
        &amount_after_cancel,
    );

    // Re-apply forward (Go re-applies the cache from the momentum store in `Chain.Init`; the
    // v2 coalesced store re-applies the captured branch's momentums and their cache patches).
    let insert = chain.acquire_insert("");
    for rm in branch {
        let patch_for_cache = rm.changes.clone();
        fail_if_err(chain.add_momentum_transaction(
            &insert,
            MomentumTransaction::new(rm.detailed.momentum.clone(), rm.changes),
        ));
        fail_if_err(chain.update_cache(&insert, &rm.detailed, Some(&patch_for_cache)));
    }
    insert.unlock();
    assert_eq!(
        chain.get_frontier_cache_store().unwrap().identifier(),
        prune_id
    );
    assert_eq!(
        chain
            .get_frontier_cache_store()
            .unwrap()
            .identifier()
            .height,
        prune_id.height
    );
    expect_amount(
        &chain
            .get_cache_store(cancel_id)
            .unwrap()
            .get_stake_beneficial_amount(g::USER6.address)
            .unwrap(),
        &amount_after_cancel,
    );

    z.stop_panic();
}

#[test]
fn test_cache_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(200);

    let chain = z.chain();
    assert_eq!(
        chain
            .get_frontier_cache_store()
            .unwrap()
            .identifier()
            .height,
        200
    );

    let m99 = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(99)
        .unwrap()
        .unwrap();
    // v2 rolls NomState and the coalesced chain cache back together, so `rollback_to` refuses a
    // target past the 100-height cache window before popping anything (Go checks the window
    // in `RollbackCacheTo` before its first `Pop`), and `rollback_cache_to` refuses it too.
    let insert = chain.acquire_insert("");
    let err = chain.rollback_to(&insert, m99.identifier());
    let cache_err = chain.rollback_cache_to(&insert, m99.identifier());
    insert.unlock();

    // Expect rollback to fail when trying to rollback more than rollbackCacheSize
    let err = err.expect_err("rollback past rollbackCacheSize must fail");
    assert!(
        !err.is_canonical_state_uncertain(),
        "a refused rollback must leave canonical state certain: {err}"
    );
    assert!(
        cache_err.is_err(),
        "cache rollback past rollbackCacheSize must fail"
    );
    assert_eq!(
        chain
            .get_frontier_cache_store()
            .unwrap()
            .identifier()
            .height,
        200
    );
    assert_eq!(
        chain
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap()
            .height,
        200
    );

    let m100 = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_momentum_by_height(100)
        .unwrap()
        .unwrap();
    let insert = chain.acquire_insert("");
    let err = chain
        .rollback_to(&insert, m100.identifier())
        .and_then(|()| chain.rollback_cache_to(&insert, m100.identifier()));
    insert.unlock();
    assert!(
        err.is_ok(),
        "rollback within rollbackCacheSize must succeed: {err:?}"
    );
    assert_eq!(
        chain
            .get_frontier_cache_store()
            .unwrap()
            .identifier()
            .height,
        100
    );

    z.stop_panic();
}

// =============================================================================
// 4. momentum_range_test.go
// =============================================================================

#[test]
fn test_get_momentums_by_height_capped_at_frontier() {
    let z = new_mock_zenon();
    z.insert_new_momentum();
    z.insert_new_momentum();

    let store = z.chain().get_frontier_momentum_store().unwrap();
    let frontier = store.get_frontier_momentum().unwrap().unwrap();

    let momentums = store
        .get_momentums_by_height(frontier.height - 1, true, 10)
        .unwrap();
    assert_eq!(momentums.len(), 2);
    assert_eq!(momentums.last().unwrap().height, frontier.height);

    let momentums = store
        .get_momentums_by_height(frontier.height + 5, true, 10)
        .unwrap();
    assert_eq!(momentums.len(), 0);

    z.stop_panic();
}

// =============================================================================
// 5. rollback_orphan_test.go
// =============================================================================

#[test]
fn test_rollback_evicts_orphaned_receive() {
    let z = new_mock_zenon();
    z.insert_momentums_to(3);
    let before = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();

    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum();
    let recv = z
        .insert_receive_block(send.header(), None, None, SKIP_VM_CHANGES)
        .unwrap();

    let chain = z.chain();
    let insert = chain.acquire_insert("rollback orphan test");
    fail_if_err(chain.rollback_to(&insert, before));
    insert.unlock();

    let frontier = chain.get_frontier_momentum_store().unwrap();
    let send_on_chain = frontier.get_account_block_by_hash(send.hash).unwrap();
    let orphans = chain
        .get_all_uncommitted_account_blocks()
        .into_iter()
        .filter(|b| b.hash == recv.hash)
        .count();
    assert!(
        !(orphans > 0 && send_on_chain.is_none()),
        "pool kept receive {} whose send {} is no longer on chain",
        recv.hash,
        send.hash
    );

    z.insert_new_momentum();
    let new_frontier = chain
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();
    assert_eq!(new_frontier.height, before.height + 1);

    z.stop_panic();
}

#[test]
fn test_rollback_keeps_unrelated_pending() {
    let z = new_mock_zenon();
    z.insert_momentums_to(3);

    let send1 = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum(); // M4
    let before = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();

    let send1b = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(2_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();
    z.insert_new_momentum(); // M5

    let send3 = z
        .insert_send_block(
            AccountBlock {
                address: g::USER3.address,
                to_address: g::USER4.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                momentum_acknowledged: before,
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();

    let chain = z.chain();
    let insert = chain.acquire_insert("rollback keep unrelated");
    fail_if_err(chain.rollback_to(&insert, before));
    insert.unlock();

    let pending = chain.get_all_uncommitted_account_blocks();
    assert!(
        pending.iter().any(|b| b.hash == send3.hash),
        "unrelated pending block from User3 was lost after rollback"
    );
    assert!(
        !pending.iter().any(|b| b.hash == send1b.hash),
        "send1b should have been evicted"
    );
    let send_on_chain = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_account_block_by_hash(send1.hash)
        .unwrap();
    assert!(send_on_chain.is_some(), "send1 should still be on chain");

    z.stop_panic();
}

#[test]
fn test_rollback_replaces_momentum_drops_stale_acknowledged() {
    let z = new_mock_zenon();
    z.insert_momentums_to(3);
    let m3 = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();

    z.insert_new_momentum();
    let m4 = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();

    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();

    let chain = z.chain();
    let insert = chain.acquire_insert("rollback fork test");
    fail_if_err(chain.rollback_to(&insert, m3));
    insert.unlock();

    z.insert_send_block(
        AccountBlock {
            address: g::USER3.address,
            to_address: g::USER4.address,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from(99_i64),
            ..AccountBlock::default()
        },
        None,
        SKIP_VM_CHANGES,
    );
    z.insert_new_momentum();
    let new_m4 = chain
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();
    assert_ne!(new_m4.hash, m4.hash, "expected fork with different hash");

    z.insert_new_momentum();
    let send_on_chain = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_account_block_by_hash(send.hash)
        .unwrap();
    assert!(
        send_on_chain.is_none(),
        "stale-acknowledged send was cemented"
    );
    assert!(
        !chain
            .get_all_uncommitted_account_blocks()
            .iter()
            .any(|b| b.hash == send.hash),
        "stale-acknowledged send still pending"
    );

    z.stop_panic();
}

#[test]
fn test_rollback_canonical_ack_keeps_valid_pending() {
    let z = new_mock_zenon();
    z.insert_momentums_to(3);
    z.insert_new_momentum();
    let m4 = z
        .chain()
        .get_frontier_momentum_store()
        .unwrap()
        .identifier()
        .unwrap();
    z.insert_new_momentum();

    let send = z
        .insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                momentum_acknowledged: m4,
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        )
        .unwrap();

    let chain = z.chain();
    let insert = chain.acquire_insert("rollback canonical ack");
    fail_if_err(chain.rollback_to(&insert, m4));
    insert.unlock();

    assert!(
        chain
            .get_all_uncommitted_account_blocks()
            .iter()
            .any(|b| b.hash == send.hash),
        "pending send with canonical MA dropped"
    );

    z.insert_new_momentum();
    let send_on_chain = chain
        .get_frontier_momentum_store()
        .unwrap()
        .get_account_block_by_hash(send.hash)
        .unwrap();
    assert!(
        send_on_chain.is_some(),
        "pending send with canonical MA dropped during rebuild"
    );

    z.stop_panic();
}

// =============================================================================
// 6. spork_address_binding_test.go
// =============================================================================

fn open_chain_store(dir: &std::path::Path) -> VersionedStore {
    VersionedStore::open_redb(dir, StoreConfig::default()).expect("open chain db")
}

/// Opens the persistent chain database in `dir`, runs `Chain::init` (which binds/verifies the
/// genesis spork address when `bind_spork_metadata`), then stops the chain.
fn start_chain_with(
    dir: &std::path::Path,
    genesis_cfg: &GenesisConfig,
    bind_spork_metadata: bool,
) -> Result<(), ChainError> {
    let params = Arc::new(ProtocolParams::alphanet().with_spork_address(genesis_cfg.spork_address));
    let genesis = new_genesis_with_params(genesis_cfg, Arc::clone(&params));
    let c = Chain::with_params(
        open_chain_store(dir),
        dir.display().to_string(),
        bind_spork_metadata,
        Some(genesis),
        params,
    );
    let init_res = c.init();
    c.stop().expect("stop chain");
    init_res
}

fn start_chain(dir: &std::path::Path, genesis_cfg: &GenesisConfig) -> Result<(), ChainError> {
    start_chain_with(dir, genesis_cfg, true)
}

fn stored_spork_binding(dir: &std::path::Path) -> Option<Vec<u8>> {
    let mut store = open_chain_store(dir);
    let stored = store
        .get_metadata(SPORK_ADDRESS_METADATA_KEY)
        .expect("read spork metadata");
    store.stop().expect("close chain db");
    stored
}

fn with_spork_address(addr: Address) -> GenesisConfig {
    let mut cfg = g::EMBEDDED_GENESIS.clone();
    cfg.spork_address = Some(addr);
    cfg
}

fn scratch(prefix: &str) -> ScratchDir {
    ScratchDir::new(prefix).unwrap()
}

#[test]
fn test_chain_init_binds_spork_address() {
    let chain_dir = scratch("chain-spork-bind");
    let original = g::EMBEDDED_GENESIS.clone();
    let other = with_spork_address(g::USER1.address);

    assert_eq!(
        new_genesis_with_params(&original, Arc::new(ProtocolParams::alphanet()))
            .get_genesis_momentum()
            .hash,
        new_genesis_with_params(&other, Arc::new(ProtocolParams::alphanet()))
            .get_genesis_momentum()
            .hash,
        "genesis momentum hash should not commit to spork address"
    );

    start_chain(chain_dir.path(), &original).expect("first start");

    let err = start_chain(chain_dir.path(), &other)
        .expect_err("reopening with different spork address must fail");
    assert!(
        matches!(err, ChainError::SporkAddressMismatch(_)),
        "expected SporkAddressMismatch, got {err:?}"
    );

    start_chain(chain_dir.path(), &original)
        .expect("reopening with original spork address must succeed");
}

#[test]
fn test_chain_init_rejects_corrupt_spork_address_record() {
    let chain_dir = scratch("chain-spork-corrupt");
    start_chain(chain_dir.path(), &g::EMBEDDED_GENESIS).expect("first start");

    let mut raw = open_chain_store(chain_dir.path());
    raw.put_metadata(SPORK_ADDRESS_METADATA_KEY, &[1, 2, 3])
        .expect("write corrupt metadata");
    raw.stop().expect("close raw chain db");
    drop(raw);

    let err = start_chain(chain_dir.path(), &g::EMBEDDED_GENESIS)
        .expect_err("corrupt spork-address record must be rejected");
    let want = g::EMBEDDED_GENESIS.spork_address.expect("spork address");
    assert_eq!(
        err.to_string(),
        format!(
            "genesis: spork address mismatch: stored=010203 want={}",
            encode_hex(want.bytes())
        )
    );
}

#[test]
fn test_chain_init_binds_existing_database_on_first_start() {
    // An existing chain database without a spork-address record (Go drops the record; the v2
    // store has no metadata delete, so the database is created before binding is enforced).
    let chain_dir = scratch("chain-spork-existing");
    start_chain_with(chain_dir.path(), &g::EMBEDDED_GENESIS, false).expect("first start");
    assert_eq!(stored_spork_binding(chain_dir.path()), None);

    let other = with_spork_address(g::USER1.address);
    start_chain(chain_dir.path(), &other).expect("bind new spork address");
    assert_eq!(
        stored_spork_binding(chain_dir.path()),
        Some(g::USER1.address.bytes().to_vec())
    );

    let err = start_chain(chain_dir.path(), &g::EMBEDDED_GENESIS)
        .expect_err("original spork address must now fail mismatch");
    assert!(
        matches!(err, ChainError::SporkAddressMismatch(_)),
        "expected SporkAddressMismatch, got {err:?}"
    );
}

/// State backend whose commits after the first `ok_commits` fail (the plasma profile of the
/// mock network commits; the spork-address metadata write does not).
struct FailingMetadataBackend {
    inner: MemEngine,
    ok_commits: usize,
    commits: AtomicU64,
    err_msg: String,
}

impl StateBackend for FailingMetadataBackend {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        self.inner.snapshot()
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        let n = self.commits.fetch_add(1, Ordering::SeqCst);
        if n >= self.ok_commits as u64 {
            return Err(StoreError::Io(std::io::Error::other(self.err_msg.clone())));
        }
        self.inner.commit_batch(batch)
    }
}

#[test]
fn test_chain_init_fails_when_spork_address_binding_is_not_persisted() {
    let chain_dir = scratch("chain-spork-meta-fail");
    let backend = Arc::new(FailingMetadataBackend {
        inner: MemEngine::new(),
        ok_commits: 1,
        commits: AtomicU64::new(0),
        err_msg: "injected metadata write failure".to_string(),
    });
    let height_log = Arc::new(
        HeightLog::open_with(chain_dir.path(), HeightLogConfig::default()).expect("height log"),
    );
    let store = VersionedStore::from_parts_in_dir(
        backend as Arc<dyn StateBackend>,
        height_log,
        None,
        StoreConfig::default(),
    )
    .expect("open chain db");
    let params = Arc::new(ProtocolParams::alphanet());
    let genesis = new_genesis_with_params(&g::EMBEDDED_GENESIS, Arc::clone(&params));
    let c = Chain::with_params(store, "mem", true, Some(genesis), params);
    let init_err = c
        .init()
        .expect_err("init must fail when metadata put fails");
    c.stop().expect("stop chain");
    assert!(
        init_err
            .to_string()
            .contains("injected metadata write failure"),
        "unexpected error: {init_err}"
    );
}

// =============================================================================
// 7. uncommitted_listing_rollback_test.go
// =============================================================================

#[test]
fn test_uncommitted_listing_during_momentum_rollback() {
    let z = new_mock_zenon();
    z.insert_momentums_to(3);

    const ROUNDS: usize = 10;
    const READERS: usize = 4;

    let panics = Arc::new(AtomicU64::new(0));

    for round in 0..ROUNDS {
        let before = z
            .chain()
            .get_frontier_momentum_store()
            .unwrap()
            .identifier()
            .unwrap();
        z.insert_send_block(
            AccountBlock {
                address: g::USER1.address,
                to_address: g::USER2.address,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from(1_i64),
                ..AccountBlock::default()
            },
            None,
            SKIP_VM_CHANGES,
        );
        z.insert_new_momentum();
        let _ = z.chain().get_frontier_account_store(g::USER1.address);

        let stop = Arc::new(AtomicBool::new(false));
        let barrier = Arc::new(Barrier::new(READERS + 1));
        let mut handles = Vec::with_capacity(READERS);
        for _ in 0..READERS {
            let chain = z.chain();
            let stop = Arc::clone(&stop);
            let barrier = Arc::clone(&barrier);
            let panics = Arc::clone(&panics);
            handles.push(thread::spawn(move || {
                let run_once = || {
                    let _ = chain.get_all_uncommitted_account_blocks();
                    let _ = chain.get_uncommitted_account_blocks_by_address(g::USER1.address);
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_once)).is_err() {
                    panics.fetch_add(1, Ordering::SeqCst);
                }
                barrier.wait();
                while !stop.load(Ordering::Relaxed) {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_once)).is_err() {
                        panics.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }));
        }
        barrier.wait();

        let chain = z.chain();
        let insert = chain.acquire_insert("uncommitted listing rollback test");
        let rollback_res = chain.rollback_to(&insert, before);
        insert.unlock();
        stop.store(true, Ordering::Relaxed);
        for h in handles {
            let _ = h.join();
        }
        fail_if_err(rollback_res);

        assert_eq!(
            panics.load(Ordering::SeqCst),
            0,
            "round {round}: listing uncommitted blocks panicked during rollback"
        );
        assert!(
            chain
                .get_uncommitted_account_blocks_by_address(g::USER1.address)
                .is_empty(),
            "round {round}: rolled-back account blocks still listed"
        );
    }

    z.stop_panic();
}
