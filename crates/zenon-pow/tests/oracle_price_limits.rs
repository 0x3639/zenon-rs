//! Prices past 64 bits, and targets, denominators and prices of zero: section `price_limits` of
//! `testdata/vectors/pow_dp.json`, generated from the real go-zenon-v1. No block on a chain
//! brings these inputs, but go-zenon-v1 defines an answer for all of them.

use std::path::Path;

use serde::Deserialize;
use zenon_abi::definition::PlasmaVariables;
use zenon_nom::AccountBlock;
use zenon_pow::dp::DynamicPlasma;

#[derive(Deserialize)]
struct Vectors {
    price_limits: PriceLimits,
}

#[derive(Deserialize)]
struct PriceLimits {
    next_price: Vec<NextPrice>,
    compute_base_plasma: Vec<ComputeBasePlasma>,
}

#[derive(Deserialize)]
struct NextPrice {
    name: String,
    vars: Vars,
    price: u64,
    used_plasma: u64,
    target_plasma: u64,
    next_price: u64,
}

#[derive(Deserialize)]
struct Vars {
    max_base_plasma_in_momentum: u64,
    fused_plasma_target: u64,
    pow_plasma_target: u64,
    max_price_change_percent: u8,
    price_change_denominator: u8,
}

#[derive(Deserialize)]
struct ComputeBasePlasma {
    name: String,
    fusion_price: u64,
    work_price: u64,
    base_plasma: u64,
    fused_plasma: u64,
    difficulty: u64,
    out_fused_base_plasma: u64,
    out_pow_base_plasma: u64,
}

fn price_limits() -> PriceLimits {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/pow_dp.json");
    let vectors: Vectors = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    vectors.price_limits
}

/// Checks the selected cases and returns how many there are.
fn check_next_prices(select: impl Fn(&NextPrice) -> bool) -> usize {
    let cases = price_limits().next_price;
    let cases: Vec<_> = cases.iter().filter(|c| select(c)).collect();
    for case in &cases {
        let config = PlasmaVariables {
            max_base_plasma_in_momentum: case.vars.max_base_plasma_in_momentum,
            fused_plasma_target: case.vars.fused_plasma_target,
            pow_plasma_target: case.vars.pow_plasma_target,
            max_price_change_percent: case.vars.max_price_change_percent,
            price_change_denominator: case.vars.price_change_denominator,
        };
        let plasma = DynamicPlasma::with_prices(case.price, case.price, config);
        assert_eq!(
            plasma.next_resource_price(case.price, case.used_plasma, case.target_plasma),
            case.next_price,
            "{}",
            case.name
        );
    }
    cases.len()
}

fn divides_by_zero(case: &NextPrice) -> bool {
    case.target_plasma == 0 || case.vars.price_change_denominator == 0
}

#[test]
fn a_price_past_64_bits_saturates() {
    assert_eq!(check_next_prices(|case| !divides_by_zero(case)), 7);
}

#[test]
fn a_zero_target_or_denominator_keeps_the_price() {
    assert_eq!(check_next_prices(divides_by_zero), 3);
}

#[test]
fn base_plasma_is_attributed_with_prices_of_zero() {
    let cases = price_limits().compute_base_plasma;
    assert_eq!(cases.len(), 3);
    for case in &cases {
        let plasma = DynamicPlasma::with_prices(
            case.fusion_price,
            case.work_price,
            PlasmaVariables::defaults(),
        );
        let base = plasma.compute_base_plasma(&AccountBlock {
            base_plasma: case.base_plasma,
            fused_plasma: case.fused_plasma,
            difficulty: case.difficulty,
            ..Default::default()
        });
        assert_eq!(
            (base.fusion, base.pow),
            (case.out_fused_base_plasma, case.out_pow_base_plasma),
            "{}",
            case.name
        );
    }
}
