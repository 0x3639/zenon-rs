//! Replays Dynamic Plasma price vectors taken from go-zenon-v1 (commit 5bc3368).
//!
//! The generator is `crates/zenon-vm/tests/vectors/zz_hardening_vectors_test.go.txt`. The cases
//! cover prices that pass 2^64, 129-bit products, and settings no contract call can store.

use std::sync::OnceLock;

use serde::Deserialize;
use zenon_abi::definition::PlasmaVariables;
use zenon_common::types::BasePlasma;
use zenon_nom::AccountBlock;
use zenon_pow::dp::DynamicPlasma;

#[derive(Debug, Deserialize)]
struct PriceVector {
    price: u64,
    used: u64,
    target: u64,
    max_pct: u8,
    denominator: u8,
    next: u64,
}

#[derive(Debug, Deserialize)]
struct BasePlasmaVector {
    fused: u64,
    difficulty: u64,
    base: u64,
    fusion_price: u64,
    work_price: u64,
    base_fused: u64,
    base_work: u64,
}

#[derive(Deserialize)]
struct Vectors {
    next_resource_price: Vec<PriceVector>,
    compute_base_plasma: Vec<BasePlasmaVector>,
}

fn vectors() -> &'static Vectors {
    static VECTORS: OnceLock<Vectors> = OnceLock::new();
    VECTORS.get_or_init(|| {
        serde_json::from_str(include_str!("vectors/dynamic_plasma.json"))
            .expect("dynamic_plasma.json parses")
    })
}

#[test]
fn next_resource_price_matches_go() {
    let mut wrong = Vec::new();
    for v in &vectors().next_resource_price {
        let config = PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: v.target,
            pow_plasma_target: v.target,
            max_price_change_percent: v.max_pct,
            price_change_denominator: v.denominator,
        };
        let dp = DynamicPlasma::with_prices(v.price, v.price, config);
        let got =
            std::panic::catch_unwind(|| [dp.next_fusion_price(v.used), dp.next_work_price(v.used)]);
        if !matches!(got, Ok(got) if got == [v.next; 2]) {
            wrong.push(format!("{v:?}: got {got:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn compute_base_plasma_matches_go() {
    let mut wrong = Vec::new();
    for v in &vectors().compute_base_plasma {
        let dp =
            DynamicPlasma::with_prices(v.fusion_price, v.work_price, PlasmaVariables::defaults());
        let block = AccountBlock {
            fused_plasma: v.fused,
            difficulty: v.difficulty,
            base_plasma: v.base,
            ..Default::default()
        };
        let got = std::panic::catch_unwind(|| dp.compute_base_plasma(&block));
        if !matches!(&got, Ok(got) if *got == BasePlasma::new(v.base_fused, v.base_work)) {
            wrong.push(format!("{v:?}: got {got:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
