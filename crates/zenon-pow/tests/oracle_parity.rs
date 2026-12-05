//! Golden Go-oracle differential parity tests against `testdata/vectors/pow_dp.json`.
//!
//! Verifies 100% parity across all sections generated from `github.com/zenon-network/go-zenon`
//! (`dev`, commit `175f30560fa7347880f0c98cabb1ad27ba849f06`):
//! - 27 protocol constants
//! - 14 PoW thresholds (post-DP unsigned `u64` vs PR #346 legacy signed `int64` wraparound)
//! - 12 `CheckPoWNonce` vs `CheckPoWNonceLegacy` checks
//! - 28 conversions (9 difficulty->plasma, 7 plasma->difficulty, 12 fused_amount->plasma)
//! - 13 Dynamic Plasma single-step price updates + 20-step ramp/decay trajectory
//! - 6 `ComputeBasePlasma` attributions (and total sum check)
//! - 13 `ValidPrice` checks (including v1 fallback & u64-overflowing fusion price)
//! - 4 `HigherPrice` comparisons (including exact Go error strings)
//! - 18 `GetBasePlasmaForAccountBlock` cases (pre-DP vs post-DP, ABI selector resolution)

use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

use serde::Deserialize;
use zenon_abi::constants::{
    VmError, AB_BYTE_DATA_PLASMA, ACCOUNT_BLOCK_BASE_PLASMA, ALPHANET_PLASMA_TABLE,
    COST_PER_FUSION_UNIT, EMBEDDED_SIMPLE_PLASMA, EMBEDDED_W_DOUBLE_RESPONSE, EMBEDDED_W_RESPONSE,
    MAX_DATA_LENGTH, MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK as PRE_DP_MAX_DIFFICULTY,
    MAX_FUSION_PLASMA_FOR_ACCOUNT as PRE_DP_MAX_FUSION_PLASMA,
    MAX_FUSION_UNITS_PER_ACCOUNT as PRE_DP_MAX_FUSION_UNITS,
    MAX_FUSSED_AMOUNT_FOR_ACCOUNT as PRE_DP_MAX_FUSED_AMOUNT,
    MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK as PRE_DP_MAX_POW_PLASMA, PLASMA_PER_FUSION_UNIT,
    POW_DIFFICULTY_PER_PLASMA,
};
use zenon_abi::definition::{
    abi_for_address, PlasmaVariables, DEFAULT_FUSED_TARGET, DEFAULT_MAX_BASE_PLASMA,
    DEFAULT_MAX_PRICE_CHANGE_PCT, DEFAULT_POW_TARGET, DEFAULT_PRICE_CHANGE_DENOM, FUSE_METHOD_NAME,
    SPORK_CREATE_METHOD_NAME,
};
use zenon_common::encoding::hex;
use zenon_common::math::I512;
use zenon_common::types::{
    is_embedded_address, Address, Hash, PILLAR_CONTRACT, PLASMA_CONTRACT, SPORK_CONTRACT,
};
use zenon_nom::{AccountBlock, Momentum, Nonce, DYNAMIC_PLASMA_MOMENTUM_VERSION};
use zenon_pow::dp::{
    self, difficulty_to_plasma, fused_amount_to_plasma_opt, get_base_plasma_for_account_block,
    get_difficulty_for_plasma, max_contract_blocks, pre_dp, DpError, DynamicPlasma,
    MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK, MAX_FUSED_AMOUNT_FOR_ACCOUNT, MAX_FUSION_PLASMA_FOR_ACCOUNT,
    MAX_FUSION_UNITS_PER_ACCOUNT, MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK, MIN_RESOURCE_PRICE,
    PRICE_SCALE_FACTOR,
};
use zenon_pow::pow::{
    check_pow_nonce, check_pow_nonce_legacy, get_account_block_hash, get_target_by_difficulty,
    get_target_by_difficulty_legacy, get_threshold_by_difficulty, get_threshold_by_difficulty_big,
    get_threshold_by_difficulty_legacy, hash_with_nonce,
};

#[derive(Debug, Deserialize)]
struct PowDpVectors {
    constants: PowDpConstants,
    pow_thresholds: Vec<PoWThresholdVector>,
    pow_nonce_checks: Vec<PoWNonceCheckVector>,
    difficulty_conversions: Vec<DifficultyConvVector>,
    required_plasma_to_difficulty: Vec<PlasmaToDiffVector>,
    fused_amount_conversions: Vec<FusedAmountConvVector>,
    dynamic_price_steps: Vec<DynamicPriceStepVector>,
    dynamic_price_trajectory: Vec<PriceTrajectoryPoint>,
    compute_base_plasma_cases: Vec<ComputeBasePlasmaVector>,
    valid_price_cases: Vec<ValidPriceVector>,
    higher_price_cases: Vec<HigherPriceVector>,
    block_base_plasma_cases: Vec<BlockBasePlasmaVector>,
}

#[derive(Debug, Deserialize)]
struct PowDpConstants {
    account_block_base_plasma: u64,
    ab_byte_data_plasma: u64,
    embedded_simple_plasma: u64,
    embedded_w_response: u64,
    embedded_w_double_response: u64,
    plasma_per_fusion_unit: u64,
    cost_per_fusion_unit: u64,
    pow_difficulty_per_plasma: u64,
    max_data_length: usize,
    pre_dp_max_fusion_units: u64,
    pre_dp_max_fusion_plasma: u64,
    pre_dp_max_fused_amount: u64,
    pre_dp_max_pow_plasma: u64,
    pre_dp_max_difficulty: u64,
    post_dp_max_fusion_units: u64,
    post_dp_max_fusion_plasma: u64,
    post_dp_max_fused_amount: u64,
    post_dp_max_pow_plasma: u64,
    post_dp_max_difficulty: u64,
    min_resource_price: u64,
    price_scale_factor: u64,
    default_max_base_plasma_in_momentum: u64,
    default_fused_plasma_target: u64,
    default_pow_plasma_target: u64,
    default_max_price_change_percent: u8,
    default_price_change_denominator: u8,
    default_max_contract_blocks: u64,
}

#[derive(Debug, Deserialize)]
struct PoWThresholdVector {
    name: String,
    difficulty: u64,
    post_dp_threshold_u64: u64,
    post_dp_target_le_hex: String,
    legacy_threshold_u64: u64,
    legacy_target_le_hex: String,
    diverges_pre_vs_post: bool,
}

#[derive(Debug, Deserialize)]
struct PoWNonceCheckVector {
    name: String,
    address: String,
    previous_hash: String,
    data_hash_hex: String,
    difficulty: u64,
    nonce_hex: String,
    digest_first8_hex: String,
    digest_le_u64: u64,
    check_pow_nonce: bool,
    check_pow_nonce_legacy: bool,
}

#[derive(Debug, Deserialize)]
struct DifficultyConvVector {
    name: String,
    difficulty: u64,
    pre_dp_plasma: u64,
    post_dp_plasma: u64,
}

#[derive(Debug, Deserialize)]
struct PlasmaToDiffVector {
    name: String,
    required_plasma: u64,
    pre_dp_difficulty: u64,
    pre_dp_error: Option<String>,
    post_dp_difficulty: u64,
    post_dp_error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FusedAmountConvVector {
    name: String,
    amount_dec: String,
    amount_is_nil: bool,
    pre_dp_plasma: u64,
    post_dp_plasma: u64,
}

#[derive(Debug, Deserialize)]
struct PlasmaVariablesJson {
    max_base_plasma_in_momentum: u64,
    fused_plasma_target: u64,
    pow_plasma_target: u64,
    max_price_change_percent: u8,
    price_change_denominator: u8,
}

impl From<&PlasmaVariablesJson> for PlasmaVariables {
    fn from(v: &PlasmaVariablesJson) -> Self {
        Self {
            max_base_plasma_in_momentum: v.max_base_plasma_in_momentum,
            fused_plasma_target: v.fused_plasma_target,
            pow_plasma_target: v.pow_plasma_target,
            max_price_change_percent: v.max_price_change_percent,
            price_change_denominator: v.price_change_denominator,
        }
    }
}

#[derive(Debug, Deserialize)]
struct DynamicPriceStepVector {
    name: String,
    vars: PlasmaVariablesJson,
    current_fusion_price: u64,
    current_work_price: u64,
    used_fused_base_plasma: u64,
    used_pow_base_plasma: u64,
    next_fusion_price: u64,
    next_work_price: u64,
}

#[derive(Debug, Deserialize)]
struct PriceTrajectoryPoint {
    step: usize,
    used_fused_base_plasma: u64,
    used_pow_base_plasma: u64,
    fusion_price: u64,
    work_price: u64,
}

#[derive(Debug, Deserialize)]
struct ComputeBasePlasmaVector {
    name: String,
    fusion_price: u64,
    work_price: u64,
    is_embedded_sender: bool,
    base_plasma: u64,
    fused_plasma: u64,
    difficulty: u64,
    out_fused_base_plasma: u64,
    out_pow_base_plasma: u64,
}

#[derive(Debug, Deserialize)]
struct ValidPriceVector {
    name: String,
    momentum_version: u64,
    fusion_price: u64,
    work_price: u64,
    is_embedded_sender: bool,
    base_plasma: u64,
    fused_plasma: u64,
    difficulty: u64,
    valid: bool,
}

#[derive(Debug, Deserialize)]
struct HigherPriceBlockInput {
    base_plasma: u64,
    fused_plasma: u64,
    difficulty: u64,
}

#[derive(Debug, Deserialize)]
struct HigherPriceVector {
    name: String,
    fusion_price: u64,
    work_price: u64,
    block_a: HigherPriceBlockInput,
    block_b: HigherPriceBlockInput,
    result: String,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BlockBasePlasmaVector {
    name: String,
    dp_enforced: bool,
    block_type: u64,
    address: String,
    to_address: String,
    data_len: usize,
    data_hex_prefix: String,
    base_plasma: u64,
    error: Option<String>,
}

fn load_vectors() -> PowDpVectors {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/vectors/pow_dp.json");
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("failed to parse pow_dp.json")
}

fn make_dp_momentum(version: u64, fusion_price: u64, work_price: u64) -> Momentum {
    Momentum {
        version,
        next_fusion_price: fusion_price,
        next_work_price: work_price,
        ..Default::default()
    }
}

#[test]
fn oracle_constants_parity() {
    let v = load_vectors();
    let c = &v.constants;

    assert_eq!(ACCOUNT_BLOCK_BASE_PLASMA, c.account_block_base_plasma);
    assert_eq!(AB_BYTE_DATA_PLASMA, c.ab_byte_data_plasma);
    assert_eq!(EMBEDDED_SIMPLE_PLASMA, c.embedded_simple_plasma);
    assert_eq!(EMBEDDED_W_RESPONSE, c.embedded_w_response);
    assert_eq!(EMBEDDED_W_DOUBLE_RESPONSE, c.embedded_w_double_response);
    assert_eq!(PLASMA_PER_FUSION_UNIT, c.plasma_per_fusion_unit);
    assert_eq!(COST_PER_FUSION_UNIT, c.cost_per_fusion_unit);
    assert_eq!(POW_DIFFICULTY_PER_PLASMA, c.pow_difficulty_per_plasma);
    assert_eq!(MAX_DATA_LENGTH, c.max_data_length);
    assert_eq!(PRE_DP_MAX_FUSION_UNITS, c.pre_dp_max_fusion_units);
    assert_eq!(PRE_DP_MAX_FUSION_PLASMA, c.pre_dp_max_fusion_plasma);
    assert_eq!(PRE_DP_MAX_FUSED_AMOUNT, c.pre_dp_max_fused_amount);
    assert_eq!(PRE_DP_MAX_POW_PLASMA, c.pre_dp_max_pow_plasma);
    assert_eq!(PRE_DP_MAX_DIFFICULTY, c.pre_dp_max_difficulty);
    assert_eq!(MAX_FUSION_UNITS_PER_ACCOUNT, c.post_dp_max_fusion_units);
    assert_eq!(MAX_FUSION_PLASMA_FOR_ACCOUNT, c.post_dp_max_fusion_plasma);
    assert_eq!(MAX_FUSED_AMOUNT_FOR_ACCOUNT, c.post_dp_max_fused_amount);
    assert_eq!(MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK, c.post_dp_max_pow_plasma);
    assert_eq!(MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK, c.post_dp_max_difficulty);
    assert_eq!(MIN_RESOURCE_PRICE, c.min_resource_price);
    assert_eq!(PRICE_SCALE_FACTOR, c.price_scale_factor);
    assert_eq!(
        DEFAULT_MAX_BASE_PLASMA,
        c.default_max_base_plasma_in_momentum
    );
    assert_eq!(DEFAULT_FUSED_TARGET, c.default_fused_plasma_target);
    assert_eq!(DEFAULT_POW_TARGET, c.default_pow_plasma_target);
    assert_eq!(
        DEFAULT_MAX_PRICE_CHANGE_PCT,
        c.default_max_price_change_percent
    );
    assert_eq!(
        DEFAULT_PRICE_CHANGE_DENOM,
        c.default_price_change_denominator
    );
    assert_eq!(
        max_contract_blocks(&PlasmaVariables::defaults()),
        c.default_max_contract_blocks
    );
}

#[test]
fn oracle_pow_thresholds_parity() {
    let v = load_vectors();
    assert_eq!(v.pow_thresholds.len(), 14);

    for tc in &v.pow_thresholds {
        let post_u64 = get_threshold_by_difficulty(tc.difficulty);
        let post_le = get_target_by_difficulty(tc.difficulty);
        let legacy_u64 = get_threshold_by_difficulty_legacy(tc.difficulty);
        let legacy_le = get_target_by_difficulty_legacy(tc.difficulty);

        assert_eq!(post_u64, tc.post_dp_threshold_u64, "case {}", tc.name);
        if tc.difficulty > 0 {
            let post_big = get_threshold_by_difficulty_big(&I512::from_u64(tc.difficulty));
            assert_eq!(post_big, tc.post_dp_threshold_u64, "case {}", tc.name);
        }
        assert_eq!(
            hex::encode_hex(&post_le),
            tc.post_dp_target_le_hex,
            "case {}",
            tc.name
        );
        assert_eq!(legacy_u64, tc.legacy_threshold_u64, "case {}", tc.name);
        assert_eq!(
            hex::encode_hex(&legacy_le),
            tc.legacy_target_le_hex,
            "case {}",
            tc.name
        );
        assert_eq!(
            post_u64 != legacy_u64,
            tc.diverges_pre_vs_post,
            "case {}",
            tc.name
        );
    }
}

#[test]
fn oracle_pow_nonce_checks_parity() {
    let v = load_vectors();
    assert_eq!(v.pow_nonce_checks.len(), 12);

    for tc in &v.pow_nonce_checks {
        let block = AccountBlock {
            address: Address::parse_panic(&tc.address),
            previous_hash: Hash::from_hex_panic(&tc.previous_hash),
            difficulty: tc.difficulty,
            nonce: Nonce::from_hex(&tc.nonce_hex).expect("valid nonce hex"),
            ..Default::default()
        };

        let dh = get_account_block_hash(&block);
        assert_eq!(dh.to_string(), tc.data_hash_hex, "case {}", tc.name);

        let digest8 = hash_with_nonce(dh, &block.nonce.data);
        assert_eq!(
            hex::encode_hex(&digest8),
            tc.digest_first8_hex,
            "case {}",
            tc.name
        );
        assert_eq!(
            u64::from_le_bytes(digest8),
            tc.digest_le_u64,
            "case {}",
            tc.name
        );

        assert_eq!(
            check_pow_nonce(&block),
            tc.check_pow_nonce,
            "case {}",
            tc.name
        );
        assert_eq!(
            check_pow_nonce_legacy(&block),
            tc.check_pow_nonce_legacy,
            "case {}",
            tc.name
        );
    }
}

#[test]
fn oracle_conversions_parity() {
    let v = load_vectors();
    assert_eq!(v.difficulty_conversions.len(), 9);
    assert_eq!(v.required_plasma_to_difficulty.len(), 7);
    assert_eq!(v.fused_amount_conversions.len(), 12);

    for tc in &v.difficulty_conversions {
        assert_eq!(
            pre_dp::difficulty_to_plasma(tc.difficulty),
            tc.pre_dp_plasma,
            "pre_dp difficulty_to_plasma case {}",
            tc.name
        );
        assert_eq!(
            difficulty_to_plasma(tc.difficulty),
            tc.post_dp_plasma,
            "post_dp difficulty_to_plasma case {}",
            tc.name
        );
    }

    for tc in &v.required_plasma_to_difficulty {
        match (
            &tc.pre_dp_error,
            pre_dp::get_difficulty_for_plasma(tc.required_plasma),
        ) {
            (None, Ok(d)) => assert_eq!(d, tc.pre_dp_difficulty, "pre_dp case {}", tc.name),
            (Some(want_err), Err(err)) => {
                assert_eq!(err.to_string(), *want_err, "pre_dp err case {}", tc.name);
                assert_eq!(tc.pre_dp_difficulty, 0);
            }
            (want, got) => panic!("pre_dp case {}: want {want:?}, got {got:?}", tc.name),
        }

        match (
            &tc.post_dp_error,
            get_difficulty_for_plasma(tc.required_plasma),
        ) {
            (None, Ok(d)) => assert_eq!(d, tc.post_dp_difficulty, "post_dp case {}", tc.name),
            (Some(want_err), Err(err)) => {
                assert_eq!(err.to_string(), *want_err, "post_dp err case {}", tc.name);
                assert_eq!(tc.post_dp_difficulty, 0);
            }
            (want, got) => panic!("post_dp case {}: want {want:?}, got {got:?}", tc.name),
        }
    }

    for tc in &v.fused_amount_conversions {
        let amt: Option<I512> = if tc.amount_is_nil {
            None
        } else {
            Some(
                I512::from_str(&tc.amount_dec)
                    .unwrap_or_else(|e| panic!("invalid amount_dec {}: {e}", tc.amount_dec)),
            )
        };

        assert_eq!(
            pre_dp::fused_amount_to_plasma_opt(amt.as_ref()),
            tc.pre_dp_plasma,
            "pre_dp fused case {}",
            tc.name
        );
        assert_eq!(
            fused_amount_to_plasma_opt(amt.as_ref()),
            tc.post_dp_plasma,
            "post_dp fused case {}",
            tc.name
        );
    }
}

#[test]
fn oracle_dynamic_price_steps_and_trajectory_parity() {
    let v = load_vectors();
    assert_eq!(v.dynamic_price_steps.len(), 13);
    assert_eq!(v.dynamic_price_trajectory.len(), 20);

    for tc in &v.dynamic_price_steps {
        let vars = PlasmaVariables::from(&tc.vars);
        let mom = make_dp_momentum(
            DYNAMIC_PLASMA_MOMENTUM_VERSION,
            tc.current_fusion_price,
            tc.current_work_price,
        );
        let calc = DynamicPlasma::new(&mom, vars);

        assert_eq!(
            calc.next_fusion_price(tc.used_fused_base_plasma),
            tc.next_fusion_price,
            "next_fusion_price case {}",
            tc.name
        );
        assert_eq!(
            calc.next_work_price(tc.used_pow_base_plasma),
            tc.next_work_price,
            "next_work_price case {}",
            tc.name
        );
    }

    let def_vars = PlasmaVariables::defaults();
    let mut cur_f = MIN_RESOURCE_PRICE;
    let mut cur_w = MIN_RESOURCE_PRICE;
    for pt in &v.dynamic_price_trajectory {
        let mom = make_dp_momentum(DYNAMIC_PLASMA_MOMENTUM_VERSION, cur_f, cur_w);
        let calc = DynamicPlasma::new(&mom, def_vars);
        cur_f = calc.next_fusion_price(pt.used_fused_base_plasma);
        cur_w = calc.next_work_price(pt.used_pow_base_plasma);
        assert_eq!(cur_f, pt.fusion_price, "trajectory step {} fusion", pt.step);
        assert_eq!(cur_w, pt.work_price, "trajectory step {} work", pt.step);
    }
}

#[test]
fn oracle_compute_base_plasma_parity() {
    let v = load_vectors();
    assert_eq!(v.compute_base_plasma_cases.len(), 6);

    let def_vars = PlasmaVariables::defaults();
    let user_addr = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    for tc in &v.compute_base_plasma_cases {
        let mom = make_dp_momentum(
            DYNAMIC_PLASMA_MOMENTUM_VERSION,
            tc.fusion_price,
            tc.work_price,
        );
        let calc = DynamicPlasma::new(&mom, def_vars);
        let block = AccountBlock {
            address: if tc.is_embedded_sender {
                PLASMA_CONTRACT
            } else {
                user_addr
            },
            base_plasma: tc.base_plasma,
            fused_plasma: tc.fused_plasma,
            difficulty: tc.difficulty,
            ..Default::default()
        };

        let bp = calc.compute_base_plasma(&block);
        assert_eq!(bp.fusion, tc.out_fused_base_plasma, "case {}", tc.name);
        assert_eq!(bp.pow, tc.out_pow_base_plasma, "case {}", tc.name);

        let total = calc.compute_total_base_plasma([&block]);
        assert_eq!(total, bp, "total single-block case {}", tc.name);
    }
}

#[test]
fn oracle_valid_price_parity() {
    let v = load_vectors();
    assert_eq!(v.valid_price_cases.len(), 13);

    let def_vars = PlasmaVariables::defaults();
    let user_addr = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");

    for tc in &v.valid_price_cases {
        let mom = make_dp_momentum(tc.momentum_version, tc.fusion_price, tc.work_price);
        let calc = DynamicPlasma::new(&mom, def_vars);
        let block = AccountBlock {
            address: if tc.is_embedded_sender {
                PILLAR_CONTRACT
            } else {
                user_addr
            },
            base_plasma: tc.base_plasma,
            fused_plasma: tc.fused_plasma,
            difficulty: tc.difficulty,
            ..Default::default()
        };

        assert_eq!(calc.valid_price(&block), tc.valid, "case {}", tc.name);
    }
}

#[test]
fn oracle_higher_price_parity() {
    let v = load_vectors();
    assert_eq!(v.higher_price_cases.len(), 4);

    let def_vars = PlasmaVariables::defaults();

    for tc in &v.higher_price_cases {
        let mom = make_dp_momentum(
            DYNAMIC_PLASMA_MOMENTUM_VERSION,
            tc.fusion_price,
            tc.work_price,
        );
        let calc = DynamicPlasma::new(&mom, def_vars);
        let a = AccountBlock {
            base_plasma: tc.block_a.base_plasma,
            fused_plasma: tc.block_a.fused_plasma,
            difficulty: tc.block_a.difficulty,
            ..Default::default()
        };
        let b = AccountBlock {
            base_plasma: tc.block_b.base_plasma,
            fused_plasma: tc.block_b.fused_plasma,
            difficulty: tc.block_b.difficulty,
            ..Default::default()
        };

        let res = calc.higher_price(&a, &b);
        match tc.result.as_str() {
            "higher" => {
                assert_eq!(res, Ok(()), "case {}", tc.name);
                assert!(tc.error.is_none());
            }
            "same" => {
                let err = res.expect_err(&format!("case {} expected same error", tc.name));
                assert_eq!(err, DpError::BlockPriceSame);
                assert_eq!(Some(err.to_string()), tc.error);
            }
            "worse" => {
                let err = res.expect_err(&format!("case {} expected worse error", tc.name));
                assert_eq!(err, DpError::BlockPriceWorse);
                assert_eq!(Some(err.to_string()), tc.error);
            }
            other => panic!("unexpected result tag {other:?} in case {}", tc.name),
        }
    }
}

#[test]
fn oracle_block_base_plasma_parity() {
    let v = load_vectors();
    assert_eq!(v.block_base_plasma_cases.len(), 18);

    // Embedded method plasma-tier resolver using real ABI selectors from `zenon-abi`.
    let resolve_tier = |to_addr: Address, data: &[u8]| -> Result<u64, VmError> {
        if !is_embedded_address(to_addr) {
            return Err(VmError::NotContractAddress);
        }
        let abi = abi_for_address(&to_addr).ok_or(VmError::ContractDoesntExist)?;
        let method = abi
            .method_by_id(data)
            .map_err(|_| VmError::ContractMethodNotFound)?;
        match (to_addr, method.name.as_str()) {
            (PLASMA_CONTRACT, FUSE_METHOD_NAME) | (SPORK_CONTRACT, SPORK_CREATE_METHOD_NAME) => {
                Ok(ALPHANET_PLASMA_TABLE.embedded_simple)
            }
            _ => Err(VmError::ContractMethodNotFound),
        }
    };

    for tc in &v.block_base_plasma_cases {
        let mut data = vec![0u8; tc.data_len];
        if !tc.data_hex_prefix.is_empty() {
            let prefix = hex::decode_hex(&tc.data_hex_prefix).expect("valid hex prefix");
            data[..prefix.len()].copy_from_slice(&prefix);
        }

        let block = AccountBlock {
            block_type: tc.block_type,
            address: Address::parse_panic(&tc.address),
            to_address: Address::parse_panic(&tc.to_address),
            data,
            ..Default::default()
        };

        let got = get_base_plasma_for_account_block(&block, tc.dp_enforced, resolve_tier);
        match (&tc.error, got) {
            (None, Ok(bp)) => assert_eq!(bp, tc.base_plasma, "case {}", tc.name),
            (Some(want_err), Err(err)) => {
                assert_eq!(err.to_string(), *want_err, "case {}", tc.name);
                assert_eq!(tc.base_plasma, 0);
            }
            (want, got) => panic!("case {}: want err={want:?}, got {got:?}", tc.name),
        }
    }

    // Touch dp::ERR_BLOCK_PRICE_* constants to guarantee exports compile and match display strings.
    assert_eq!(
        dp::ERR_BLOCK_PRICE_WORSE.to_string(),
        "block price is smaller for current block"
    );
    assert_eq!(
        dp::ERR_BLOCK_PRICE_SAME.to_string(),
        "block price is the same for current block"
    );
}
