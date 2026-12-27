//! Port of Go `pillar/worker_updater_test.go`.

use std::sync::Arc;

use zenon_abi::constants::{
    EMBEDDED_SIMPLE_PLASMA, EMBEDDED_W_DOUBLE_RESPONSE, EMBEDDED_W_RESPONSE,
};
use zenon_abi::definition::PlasmaVariables;
use zenon_common::params::{ProtocolParams, DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM};
use zenon_common::types::{
    Address, Hash, HashHeight, ACCELERATOR_CONTRACT, PILLAR_CONTRACT, TOKEN_CONTRACT,
};
use zenon_nom::{
    AccountBlock, Momentum, BLOCK_TYPE_CONTRACT_SEND, BLOCK_TYPE_USER_RECEIVE,
    BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::dp::MIN_RESOURCE_PRICE;
use zenon_pow::DynamicPlasma;

use crate::errors::PillarError;
use crate::tests::stubs::{momentum_store_at, RecordingChain, TestChain};
use crate::worker_updater::{
    is_update_block, new_update_template, price_update, update_calldata, update_plasma,
    UPDATE_FUSION_PRICE_HEADROOM,
};

#[test]
fn test_update_fused_plasma() {
    let config = PlasmaVariables {
        max_base_plasma_in_momentum: DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM,
        ..Default::default()
    };
    for work_price in [1000u64, 2500, u64::MAX] {
        for fusion_price in [1000u64, 1001, 1100, 3750, 4120, 379069] {
            let plasma = DynamicPlasma::new(
                &Momentum {
                    next_fusion_price: fusion_price,
                    next_work_price: work_price,
                    version: DYNAMIC_PLASMA_MOMENTUM_VERSION,
                    ..Default::default()
                },
                config,
            );
            for base_plasma in [
                EMBEDDED_SIMPLE_PLASMA,
                EMBEDDED_W_RESPONSE,
                EMBEDDED_W_DOUBLE_RESPONSE,
            ] {
                let price = Some(fusion_price);
                let (floor, with_headroom) = update_plasma(base_plasma, price, u64::MAX);
                assert_eq!(with_headroom, floor * UPDATE_FUSION_PRICE_HEADROOM);
                assert!(plasma.valid_price(&AccountBlock {
                    block_type: BLOCK_TYPE_USER_SEND,
                    base_plasma,
                    fused_plasma: floor,
                    ..Default::default()
                }));
                if fusion_price == MIN_RESOURCE_PRICE {
                    assert_eq!(floor, base_plasma);
                }

                // With less it pays all there is.
                for available in [with_headroom - 1, floor, floor - 1] {
                    let update = update_plasma(base_plasma, price, available);
                    assert_eq!(update, (floor, available));
                }
            }
        }
    }
    // No plasma buys an update at the highest price there can be.
    for base_plasma in [1000, EMBEDDED_W_DOUBLE_RESPONSE, u64::MAX] {
        let (floor, pays) = update_plasma(base_plasma, Some(u64::MAX), u64::MAX - 1);
        assert!(pays < floor, "base {base_plasma}");
    }
}

/// What `ComputeUpdatePlasma` of go-zenon-v1 (5bc3368, `internal/pillar/updater.go`) returned for
/// `(basePlasma, nextFusionPrice, availableFusion, isDP)`: `(floor, desired)`.
#[test]
fn update_plasma_is_that_of_go_zenon_v1() {
    const PRE: bool = false;
    const POST: bool = true;
    #[rustfmt::skip]
    let cases = [
        (52500, 1000, 0, PRE, 52500, 0),
        (52500, 1000, 52499, PRE, 52500, 52499),
        (52500, 1000, 52500, PRE, 52500, 52500),
        (52500, 1000, u64::MAX, PRE, 52500, 52500),
        (73500, 1000, 0, PRE, 73500, 0),
        (73500, 1000, 73499, PRE, 73500, 73499),
        (73500, 1000, 73500, PRE, 73500, 73500),
        (73500, 1000, u64::MAX, PRE, 73500, 73500),
        (10500001, 1000, u64::MAX, PRE, 10500001, 10500000),
        (52500, 4000, u64::MAX, PRE, 52500, 52500),
        (52500, 0, 52499, POST, 52500, 52499),
        (52500, 0, 52500, POST, 52500, 52500),
        (52500, 0, 52501, POST, 52500, 52501),
        (52500, 0, 104999, POST, 52500, 104999),
        (52500, 0, 105000, POST, 52500, 105000),
        (52500, 0, u64::MAX, POST, 52500, 105000),
        (52500, 1001, 52552, POST, 52553, 52552),
        (52500, 1001, 52553, POST, 52553, 52553),
        (52500, 1001, 52554, POST, 52553, 52554),
        (52500, 1001, 105105, POST, 52553, 105105),
        (52500, 1001, 105106, POST, 52553, 105106),
        (52500, 1001, u64::MAX, POST, 52553, 105106),
        (52500, 4000, 209999, POST, 210000, 209999),
        (52500, 4000, 210000, POST, 210000, 210000),
        (52500, 4000, 210001, POST, 210000, 210001),
        (52500, 4000, 419999, POST, 210000, 419999),
        (52500, 4000, 420000, POST, 210000, 420000),
        (52500, 4000, u64::MAX, POST, 210000, 420000),
        (73500, 0, 73499, POST, 73500, 73499),
        (73500, 0, 73500, POST, 73500, 73500),
        (73500, 0, 73501, POST, 73500, 73501),
        (73500, 0, 146999, POST, 73500, 146999),
        (73500, 0, 147000, POST, 73500, 147000),
        (73500, 0, u64::MAX, POST, 73500, 147000),
        (73500, 1001, 73573, POST, 73574, 73573),
        (73500, 1001, 73574, POST, 73574, 73574),
        (73500, 1001, 73575, POST, 73574, 73575),
        (73500, 1001, 147147, POST, 73574, 147147),
        (73500, 1001, 147148, POST, 73574, 147148),
        (73500, 1001, u64::MAX, POST, 73574, 147148),
        (73500, 4000, 293999, POST, 294000, 293999),
        (73500, 4000, 294000, POST, 294000, 294000),
        (73500, 4000, 294001, POST, 294000, 294001),
        (73500, 4000, 587999, POST, 294000, 587999),
        (73500, 4000, 588000, POST, 294000, 588000),
        (73500, 4000, u64::MAX, POST, 294000, 588000),
        (52500, 1000, 80000, POST, 52500, 80000),
        (73500, 2000000000, u64::MAX, POST, 147000000000, 210000000000),
        (73500, 4000000000, u64::MAX, POST, 294000000000, 210000000000),
        (52500, u64::MAX, u64::MAX, POST, u64::MAX, 210000000000),
        (1000, u64::MAX, u64::MAX, POST, u64::MAX, 210000000000),
        (u64::MAX, u64::MAX, u64::MAX, POST, u64::MAX, 210000000000),
    ];
    for (base_plasma, price, available, dynamic_plasma, floor, desired) in cases {
        let price = dynamic_plasma.then_some(price);
        assert_eq!(
            update_plasma(base_plasma, price, available),
            (floor, desired),
            "base {base_plasma}, price {price:?}, available {available}"
        );
    }
}

/// Only what `isCoinbaseUpdateBlock` of go-zenon-v1 takes for an own update stands in the way of
/// the next one, or is made again.
#[test]
fn an_update_is_a_user_send_to_a_contract_that_has_updates() {
    let producer = Address::parse_panic("z1qz8v73ea2vy2rrlq7skssngu8cm8mknjjkr2ju");
    let params = ProtocolParams::default();
    let update_data = update_calldata().expect("calldata");
    let is_update = |change: fn(&mut AccountBlock)| {
        let mut block = new_update_template(producer, PILLAR_CONTRACT).expect("update template");
        change(&mut block);
        is_update_block(&block, &params.embedded_w_update, &update_data)
    };
    assert!(is_update(|_| ()));
    assert!(is_update(|block| block.to_address = ACCELERATOR_CONTRACT));
    assert!(!is_update(|block| block.to_address = TOKEN_CONTRACT));
    assert!(!is_update(|block| block.to_address = block.address));
    assert!(!is_update(
        |block| block.block_type = BLOCK_TYPE_USER_RECEIVE
    ));
    assert!(!is_update(
        |block| block.block_type = BLOCK_TYPE_CONTRACT_SEND
    ));
    assert!(!is_update(|block| block.data.push(0)));
}

#[test]
fn test_price_update_replaced_predecessor_missing() {
    let producer = Address::parse_panic("z1qz8v73ea2vy2rrlq7skssngu8cm8mknjjkr2ju");
    let params = Arc::new(ProtocolParams::default());
    let test_chain = TestChain::new(Arc::clone(&params));
    let pool = RecordingChain::new(&test_chain.chain);

    let mut replaced = new_update_template(producer, PILLAR_CONTRACT).expect("update template");
    replaced.height = 3;
    replaced.previous_hash =
        Hash::from_hex_panic("06aac631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb953");

    let mut template = new_update_template(producer, PILLAR_CONTRACT).expect("update template");
    let ms = momentum_store_at(HashHeight::default());
    let err = price_update(
        &pool,
        &params,
        &ms,
        Some(MIN_RESOURCE_PRICE),
        &mut template,
        Some(&replaced),
    )
    .expect_err("expected UpdatePredecessorMissing");
    assert!(
        matches!(err, PillarError::UpdatePredecessorMissing),
        "expected UpdatePredecessorMissing, got {err:?}"
    );
    let asked = pool.asked_account_stores.lock();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0], replaced.previous());
    assert_eq!(template.height, 0);
}

// Drives price_update with a valid frontier account store and a valid momentum
// store, but a chain whose get_cache_store returns None. The guard must return
// PillarError::UpdateCacheStoreMissing without panicking inside the VM.
#[test]
fn test_price_update_cache_store_missing() {
    let producer = Address::parse_panic("z1qz8v73ea2vy2rrlq7skssngu8cm8mknjjkr2ju");
    let params = Arc::new(ProtocolParams::default());
    // An empty chain: the producer's frontier account store is valid (and empty), but the
    // chain cache holds no store at the momentum below.
    let test_chain = TestChain::new(Arc::clone(&params));
    let pool = RecordingChain::new(&test_chain.chain);

    let ms = momentum_store_at(HashHeight {
        hash: Hash::from_hex_panic(
            "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
        ),
        height: 1,
    });

    let mut template = new_update_template(producer, PILLAR_CONTRACT).expect("update template");
    let err = price_update(
        &pool,
        &params,
        &ms,
        Some(MIN_RESOURCE_PRICE),
        &mut template,
        None,
    )
    .expect_err("expected UpdateCacheStoreMissing");
    assert!(
        matches!(err, PillarError::UpdateCacheStoreMissing),
        "expected UpdateCacheStoreMissing, got {err:?}"
    );
}
