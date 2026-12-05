//! Layer-local Rust verification of `test/bend/plasma/LAWS.bend` `Pow.*` and `Dp.*` laws.
//!
//! Directly tests the pure PoW target and Dynamic Plasma pricing laws proved in
//! `test/bend/plasma/{plasma,LAWS,PROOF}.bend` against `zenon_pow::{pow, dp}` without requiring
//! upper-layer node/VM crates.

use zenon_abi::constants::{ACCOUNT_BLOCK_BASE_PLASMA, POW_DIFFICULTY_PER_PLASMA};
use zenon_abi::definition::PlasmaVariables;
use zenon_common::math::U256;
use zenon_nom::{AccountBlock, Momentum, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_pow::dp::{
    difficulty_to_plasma, DynamicPlasma, MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK,
    MAX_FUSION_PLASMA_FOR_ACCOUNT, MIN_RESOURCE_PRICE, PRICE_SCALE_FACTOR,
};
use zenon_pow::pow::{
    get_target_by_difficulty, get_target_by_difficulty_legacy, get_threshold_by_difficulty,
    get_threshold_by_difficulty_legacy,
};
use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

/// Bend `plasma/LAWS.bend::pow_target_monotonic` (PR #346):
/// For all `0 <= d1 <= d2 <= u64::MAX`, `Pow.target(d1) <= Pow.target(d2)`.
#[test]
fn bend_law_pow_target_monotonic() {
    check_prop("bend_law_pow_target_monotonic", |g| {
        let a = g.u64();
        let b = g.u64();
        let (d1, d2) = if a <= b { (a, b) } else { (b, a) };
        let t1 = u64::from_le_bytes(get_target_by_difficulty(d1));
        let t2 = u64::from_le_bytes(get_target_by_difficulty(d2));
        prop_assert!(t1 <= t2);
        Ok(())
    });
}

/// Bend `plasma/LAWS.bend::pow_target_legacy_inverts_at_half` (PR #346):
/// At `2^63` (`half_space`), unsigned target remains monotonic (`target(2^63 - 1) <= target(2^63)`),
/// while legacy target inverts (`legacy(2^63) < legacy(2^63 - 1)`) and collapses to `0` at `u64::MAX`.
#[test]
fn bend_law_pow_target_legacy_inverts_at_half() {
    let half = 1u64 << 63;
    let t_below = get_threshold_by_difficulty(half - 1);
    let t_at = get_threshold_by_difficulty(half);
    let l_below = get_threshold_by_difficulty_legacy(half - 1);
    let l_at = get_threshold_by_difficulty_legacy(half);
    let l_max = get_threshold_by_difficulty_legacy(u64::MAX);

    assert!(t_below <= t_at);
    assert_eq!(l_below, t_below);
    assert!(l_at < l_below);
    assert_eq!(l_at, 2);
    assert_eq!(l_max, 0);
    assert_eq!(get_target_by_difficulty_legacy(u64::MAX), [0u8; 8]);
}

/// Bend `plasma/LAWS.bend::compute_base_plasma_exact`:
/// Nominal base-plasma attribution conserves `block.base_plasma` exactly (`fusion + pow == base`).
#[test]
fn bend_law_compute_base_plasma_exact() {
    check_prop("bend_law_compute_base_plasma_exact", |g| {
        let fp = g.range_u64(1..=u64::MAX);
        let wp = g.range_u64(1..=u64::MAX);
        let dp = DynamicPlasma::with_prices(fp, wp, PlasmaVariables::defaults());
        let block = AccountBlock {
            base_plasma: g.range_u64(0..=5_000_000),
            fused_plasma: g.range_u64(0..=MAX_FUSION_PLASMA_FOR_ACCOUNT),
            difficulty: g.range_u64(0..=MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK),
            ..Default::default()
        };
        let split = dp.compute_base_plasma(&block);
        prop_assert_eq!(split.total(), block.base_plasma);
        if block.difficulty == 0 {
            prop_assert_eq!(split.fusion, block.base_plasma);
            prop_assert_eq!(split.pow, 0);
        } else if block.fused_plasma == 0 {
            prop_assert_eq!(split.fusion, 0);
            prop_assert_eq!(split.pow, block.base_plasma);
        }
        Ok(())
    });
}

/// Bend `plasma/LAWS.bend::dp_underpriced_confirm_refused`, `dp_multiplier_refuses_1x`, and
/// `dp_multiplier_accepts_2x_nominal_base`:
/// Verifies `valid_price` against exact 256-bit cross-multiplication and 2x fusion pricing.
#[test]
fn bend_law_dp_valid_price_cross_mul_and_2x_multiplier() {
    let dp_2x = DynamicPlasma::with_prices(
        2 * PRICE_SCALE_FACTOR,
        PRICE_SCALE_FACTOR,
        PlasmaVariables::defaults(),
    );
    let blk_1x = AccountBlock {
        base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
        fused_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
        difficulty: 0,
        ..Default::default()
    };
    let blk_2x = AccountBlock {
        base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
        fused_plasma: 2 * ACCOUNT_BLOCK_BASE_PLASMA,
        difficulty: 0,
        ..Default::default()
    };
    assert!(!dp_2x.valid_price(&blk_1x));
    assert!(dp_2x.valid_price(&blk_2x));

    // Exact cross-multiplied inequality check across arbitrary prices/blocks.
    check_prop("bend_law_dp_valid_price_cross_mul", |g| {
        let fp = g.range_u64(MIN_RESOURCE_PRICE..=100_000) * PRICE_SCALE_FACTOR;
        let wp = g.range_u64(MIN_RESOURCE_PRICE..=100_000);
        let dp = DynamicPlasma::with_prices(fp, wp, PlasmaVariables::defaults());
        let block = AccountBlock {
            base_plasma: g.range_u64(1..=1_000_000),
            fused_plasma: g.range_u64(0..=MAX_FUSION_PLASMA_FOR_ACCOUNT),
            difficulty: g.range_u64(0..=MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK),
            ..Default::default()
        };
        // Because `fp` is a multiple of `PRICE_SCALE_FACTOR`, Go's pre-truncated floor equals
        // Bend's exact `(fused * wp + pow_p * fp) * scale >= base * fp * wp`.
        let pow_p = difficulty_to_plasma(block.difficulty);
        let lhs = U256::from_u128(u128::from(block.fused_plasma) * u128::from(wp))
            .checked_add(U256::from_u128(u128::from(pow_p) * u128::from(fp)))
            .expect("129b")
            .checked_mul_u64(PRICE_SCALE_FACTOR)
            .expect("139b");
        let rhs = U256::from_u128(u128::from(fp) * u128::from(wp))
            .checked_mul_u64(block.base_plasma)
            .expect("192b");
        prop_assert_eq!(dp.valid_price(&block), lhs >= rhs);
        Ok(())
    });
}

/// Bend `plasma/LAWS.bend::dp_price_floor_held`, `dp_congestion_never_lowers_price`, and
/// `dp_step_down_euclidean_exact` (H4 #8).
#[test]
fn bend_law_dp_price_bounds_and_step_down_euclidean_exact() {
    // H4 #8 scaled to Go `MIN_RESOURCE_PRICE = 1_000`:
    // current = 2_000, used = 9, target = 10, pct = 50, denom = 20
    // delta = -1, num = -2_000 / 10 = -200, floor(-200 / 20) = -10 -> 1_990.
    // Non-multiple case: current = 2_001 -> floor(-2_001 / 10) = -201 -> floor(-201 / 20) = -11 -> 1_990
    // (whereas truncating `/` gives -200 / 20 = -10 -> 1_991!).
    let cfg = PlasmaVariables {
        max_base_plasma_in_momentum: 100,
        fused_plasma_target: 10,
        pow_plasma_target: 10,
        max_price_change_percent: 50,
        price_change_denominator: 20,
    };
    let dp = DynamicPlasma::with_prices(2_001, 2_000, cfg);
    assert_eq!(dp.next_fusion_price(9), 1_990);
    assert_eq!(dp.next_work_price(9), 1_990);

    // Pre-DP (v1) vs Post-DP (v2) context momentum price gating.
    let mom_v1 = Momentum {
        version: 1,
        next_fusion_price: 9_999,
        next_work_price: 8_888,
        ..Default::default()
    };
    let dp_v1 = DynamicPlasma::new(&mom_v1, cfg);
    assert_eq!(dp_v1.fusion_price(), MIN_RESOURCE_PRICE);
    assert_eq!(dp_v1.work_price(), MIN_RESOURCE_PRICE);

    let mom_v2 = Momentum {
        version: DYNAMIC_PLASMA_MOMENTUM_VERSION,
        ..mom_v1
    };
    let dp_v2 = DynamicPlasma::new(&mom_v2, cfg);
    assert_eq!(dp_v2.fusion_price(), 9_999);
    assert_eq!(dp_v2.work_price(), 8_888);

    // Floor held & congestion monotonicity across arbitrary safe inputs.
    check_prop("bend_law_dp_floor_and_congestion", |g| {
        let cur = g.range_u64(MIN_RESOURCE_PRICE..=(u64::MAX / 4));
        let target = g.range_u64(1..=10_000_000);
        let used = g.range_u64(0..=20_000_000);
        let pct = g.range_u64(0..=100) as u8;
        let denom = g.range_u64(1..=255) as u8;
        let vars = PlasmaVariables {
            max_base_plasma_in_momentum: target.saturating_mul(4),
            fused_plasma_target: target,
            pow_plasma_target: target,
            max_price_change_percent: pct,
            price_change_denominator: denom,
        };
        let pricer = DynamicPlasma::with_prices(cur, cur, vars);
        let next = pricer.next_fusion_price(used);
        prop_assert!(next >= MIN_RESOURCE_PRICE);
        if used > target {
            prop_assert!(next >= cur);
        } else if used < target {
            prop_assert!(next <= cur);
        } else {
            prop_assert_eq!(next, cur);
        }
        // Keep `POW_DIFFICULTY_PER_PLASMA` conversion consistent with Bend `Pow.to_plasma`.
        let diff = g.range_u64(0..=MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK);
        prop_assert_eq!(difficulty_to_plasma(diff), diff / POW_DIFFICULTY_PER_PLASMA);
        Ok(())
    });
}
