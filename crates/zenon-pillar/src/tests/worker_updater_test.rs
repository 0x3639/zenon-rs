//! Port of Go `pillar/worker_updater_test.go`.

use std::sync::Arc;

use zenon_abi::constants::{
    VmError, EMBEDDED_SIMPLE_PLASMA, EMBEDDED_W_DOUBLE_RESPONSE, EMBEDDED_W_RESPONSE,
};
use zenon_abi::definition::PlasmaVariables;
use zenon_chain::account::new_account_store;
use zenon_common::db::new_mem_db;
use zenon_common::params::{ProtocolParams, DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM};
use zenon_common::types::{Address, Hash, HashHeight, PILLAR_CONTRACT};
use zenon_nom::{AccountBlock, Momentum, BLOCK_TYPE_USER_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_pow::dp::MIN_RESOURCE_PRICE;
use zenon_pow::DynamicPlasma;
use zenon_vm::new_supervisor;
use zenon_wallet::KeyPair;

use crate::errors::PillarError;
use crate::tests::stubs::{GateBroadcaster, StubChain, StubMomentumStore};
use crate::worker::Worker;
use crate::worker_updater::{
    new_update_template, update_fused_plasma, UPDATE_FUSION_PRICE_HEADROOM,
};

#[test]
fn test_update_fused_plasma() {
    let config = PlasmaVariables {
        max_base_plasma_in_momentum: DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM,
        ..Default::default()
    };
    for work_price in [1000u64, 2500] {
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
                let with_headroom =
                    update_fused_plasma(base_plasma, fusion_price, u64::MAX).expect("headroom");
                assert_eq!(with_headroom % UPDATE_FUSION_PRICE_HEADROOM, 0);
                let floor = with_headroom / UPDATE_FUSION_PRICE_HEADROOM;
                assert!(plasma.valid_price(&AccountBlock {
                    block_type: BLOCK_TYPE_USER_SEND,
                    base_plasma,
                    fused_plasma: floor,
                    ..Default::default()
                }));
                if fusion_price == MIN_RESOURCE_PRICE {
                    assert_eq!(floor, base_plasma);
                }

                let fused = update_fused_plasma(base_plasma, fusion_price, with_headroom - 1)
                    .expect("floor when just below headroom");
                assert_eq!(fused, floor);

                let fused =
                    update_fused_plasma(base_plasma, fusion_price, floor).expect("exact floor");
                assert_eq!(fused, floor);

                let err = update_fused_plasma(base_plasma, fusion_price, floor - 1)
                    .expect_err("below floor must fail");
                assert_eq!(err, VmError::NotEnoughPlasma);
            }
        }
    }
}

#[test]
fn test_price_update_replaced_predecessor_missing() {
    let producer = Address::parse_panic("z1qz8v73ea2vy2rrlq7skssngu8cm8mknjjkr2ju");
    let pool = Arc::new(StubChain::new());
    let w = Worker::new(
        Arc::clone(&pool) as Arc<dyn zenon_chain::Chain>,
        Arc::new(new_supervisor(None, None)),
        Arc::new(GateBroadcaster { ready: true }),
        Arc::new(ProtocolParams::default()),
    );
    w.set_coinbase(Some(Arc::new(KeyPair {
        address: producer,
        ..Default::default()
    })));

    let mut replaced = new_update_template(producer, PILLAR_CONTRACT);
    replaced.height = 3;
    replaced.previous_hash =
        Hash::from_hex_panic("06aac631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb953");

    let mut template = new_update_template(producer, PILLAR_CONTRACT);
    let ms = StubMomentumStore::with_id(HashHeight::default());
    let err = w
        .price_update(&ms, MIN_RESOURCE_PRICE, &mut template, Some(&replaced))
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
    let frontier = new_account_store(producer, new_mem_db());
    let pool = Arc::new(StubChain::with_frontier(frontier));
    let w = Worker::new(
        Arc::clone(&pool) as Arc<dyn zenon_chain::Chain>,
        Arc::new(new_supervisor(None, None)),
        Arc::new(GateBroadcaster { ready: true }),
        Arc::new(ProtocolParams::default()),
    );
    w.set_coinbase(Some(Arc::new(KeyPair {
        address: producer,
        ..Default::default()
    })));

    let ms = StubMomentumStore::with_id(HashHeight {
        hash: Hash::from_hex_panic(
            "01aab631b44daf47f68810a416bea4ed3695e89c0ab9668a0ab8acb834dfb900",
        ),
        height: 1,
    });

    let mut template = new_update_template(producer, PILLAR_CONTRACT);
    let err = w
        .price_update(&ms, MIN_RESOURCE_PRICE, &mut template, None)
        .expect_err("expected UpdateCacheStoreMissing");
    assert!(
        matches!(err, PillarError::UpdateCacheStoreMissing),
        "expected UpdateCacheStoreMissing, got {err:?}"
    );
}
