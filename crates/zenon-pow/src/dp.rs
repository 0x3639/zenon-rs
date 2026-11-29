//! Dynamic Plasma resource pricing, conversion bounds, and base-plasma attribution.
//!
//! 1:1 mechanical port of Go `dp/dp.go` (preserving exact Euclidean `div_floor` division on
//! negative dividends in [`DynamicPlasma::next_resource_price`]), plus the pure pre-DP conversion
//! and base-plasma calculation helpers from Go `vm/plasma.go`.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::sync::LazyLock;

use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_traits::Zero;
use zenon_abi::constants::{
    VmError, AB_BYTE_DATA_PLASMA, ACCOUNT_BLOCK_BASE_PLASMA, COST_PER_FUSION_UNIT,
    EMBEDDED_SIMPLE_PLASMA, MAX_DATA_LENGTH, PLASMA_PER_FUSION_UNIT, POW_DIFFICULTY_PER_PLASMA,
};
use zenon_abi::definition::PlasmaVariables;
use zenon_common::bytes::big_int_to_u64_truncating;
use zenon_common::math::BIG_100;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{is_embedded_address, Address, BasePlasma};
use zenon_nom::{AccountBlock, Momentum, DYNAMIC_PLASMA_MOMENTUM_VERSION};

/// Maximum fusion units a single account can hold under Dynamic Plasma (`100_000_000`).
pub const MAX_FUSION_UNITS_PER_ACCOUNT: u64 = 100_000_000;

/// Plasma capacity granted by [`MAX_FUSION_UNITS_PER_ACCOUNT`] (`210_000_000_000`).
pub const MAX_FUSION_PLASMA_FOR_ACCOUNT: u64 =
    MAX_FUSION_UNITS_PER_ACCOUNT * PLASMA_PER_FUSION_UNIT;

/// QSR (in smallest units) required to fuse [`MAX_FUSION_UNITS_PER_ACCOUNT`]
/// (`10_000_000_000_000_000`).
pub const MAX_FUSED_AMOUNT_FOR_ACCOUNT: u64 = COST_PER_FUSION_UNIT * MAX_FUSION_UNITS_PER_ACCOUNT;

/// Maximum proof-of-work plasma a single account block may claim under Dynamic Plasma
/// (`210_000_000_000`).
pub const MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK: u64 = MAX_FUSION_PLASMA_FOR_ACCOUNT;

/// Proof-of-work difficulty yielding [`MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK`]
/// (`315_000_000_000_000`).
pub const MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK: u64 =
    MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK * POW_DIFFICULTY_PER_PLASMA;

/// Floor of both resource prices and the initial price before congestion (`1_000`).
pub const MIN_RESOURCE_PRICE: u64 = 1_000;

/// Fixed-point scale factor of resource prices (`1_000` == 1.0x base plasma).
pub const PRICE_SCALE_FACTOR: u64 = 1_000;

/// Byte length of the 4-byte ABI method selector prefixing embedded contract send data.
pub const EMBEDDED_SELECTOR_LENGTH: usize = 4;

/// [`MAX_FUSED_AMOUNT_FOR_ACCOUNT`] as a `BigInt`, for balance comparisons.
pub static MAX_FUSED_AMOUNT_FOR_ACCOUNT_BIG: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(MAX_FUSED_AMOUNT_FOR_ACCOUNT));

/// [`MAX_FUSION_PLASMA_FOR_ACCOUNT`] as a `BigInt`.
pub static MAX_FUSION_PLASMA_FOR_ACCOUNT_BIG: LazyLock<BigInt> =
    LazyLock::new(|| BigInt::from(MAX_FUSION_PLASMA_FOR_ACCOUNT));

/// Sentinel errors returned by [`DynamicPlasma::higher_price`] matching Go `dp/dp.go`
/// character-for-character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum DpError {
    /// Returned when the first block pays a lower price per unit of base plasma than the second.
    #[error("block price is smaller for current block")]
    BlockPriceWorse,
    /// Returned when both blocks pay the same price; callers break the tie by hash.
    #[error("block price is the same for current block")]
    BlockPriceSame,
}

/// Sentinel constant mirroring Go `dp.ErrBlockPriceWorse`.
pub const ERR_BLOCK_PRICE_WORSE: DpError = DpError::BlockPriceWorse;

/// Sentinel constant mirroring Go `dp.ErrBlockPriceSame`.
pub const ERR_BLOCK_PRICE_SAME: DpError = DpError::BlockPriceSame;

/// Errors returned by [`embedded_send_base_plasma`] and [`get_base_plasma_for_account_block`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum BasePlasmaError {
    /// Account-block `data` exceeds [`MAX_DATA_LENGTH`] (`verifier.ErrABDataTooBig`).
    #[error("account-block data field is too big")]
    DataTooBig,
    /// Embedded-contract lookup error from `zenon-abi` / `zenon-vm`.
    #[error(transparent)]
    Vm(#[from] VmError),
}

/// Per-momentum Dynamic Plasma pricer (`dp.DynamicPlasma`).
///
/// Prices account blocks confirmed after a context momentum using its `next_fusion_price` and
/// `next_work_price` (when `context.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION`, or
/// [`MIN_RESOURCE_PRICE`] otherwise) and the active [`PlasmaVariables`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DynamicPlasma {
    fusion_price: u64,
    work_price: u64,
    config: PlasmaVariables,
}

impl DynamicPlasma {
    /// Creates a [`DynamicPlasma`] pricer for blocks confirmed after `context`
    /// (`dp.NewDynamicPlasma`).
    pub const fn new(context: &Momentum, config: PlasmaVariables) -> Self {
        let (fusion_price, work_price) = if context.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION {
            (context.next_fusion_price, context.next_work_price)
        } else {
            (MIN_RESOURCE_PRICE, MIN_RESOURCE_PRICE)
        };
        Self {
            fusion_price,
            work_price,
            config,
        }
    }

    /// Creates a [`DynamicPlasma`] pricer for `context` using the default [`PlasmaVariables`]
    /// derived from `params` (eliminating global state).
    pub fn new_with_params(context: &Momentum, params: &ProtocolParams) -> Self {
        Self::new(context, PlasmaVariables::defaults_from_params(params))
    }

    /// Creates a [`DynamicPlasma`] pricer directly from explicit `(fusion_price, work_price)`
    /// and `config`.
    pub const fn with_prices(fusion_price: u64, work_price: u64, config: PlasmaVariables) -> Self {
        Self {
            fusion_price,
            work_price,
            config,
        }
    }

    /// Returns the active fusion resource price (in units of [`PRICE_SCALE_FACTOR`]).
    #[inline]
    pub const fn fusion_price(&self) -> u64 {
        self.fusion_price
    }

    /// Returns the active PoW work resource price (in units of [`PRICE_SCALE_FACTOR`]).
    #[inline]
    pub const fn work_price(&self) -> u64 {
        self.work_price
    }

    /// Returns the [`PlasmaVariables`] in force (`dp.Config()`).
    #[inline]
    pub const fn config(&self) -> &PlasmaVariables {
        &self.config
    }

    /// Returns the per-momentum embedded contract-block cap implied by `self.config`
    /// (`dp.MaxContractBlocksInMomentum()`).
    #[inline]
    pub const fn max_contract_blocks_in_momentum(&self) -> u64 {
        max_contract_blocks(&self.config)
    }

    /// Computes the next momentum's fusion price given `fused_base_plasma` consumed in this
    /// momentum (`dp.NextFusionPrice`).
    #[inline]
    pub fn next_fusion_price(&self, fused_base_plasma: u64) -> u64 {
        self.next_resource_price(
            self.fusion_price,
            fused_base_plasma,
            self.config.fused_plasma_target,
        )
    }

    /// Computes the next momentum's work price given `pow_base_plasma` consumed in this momentum
    /// (`dp.NextWorkPrice`).
    #[inline]
    pub fn next_work_price(&self, pow_base_plasma: u64) -> u64 {
        self.next_resource_price(
            self.work_price,
            pow_base_plasma,
            self.config.pow_plasma_target,
        )
    }

    /// Updates one resource's price given `(current_price, used_plasma, target_plasma)`
    /// (`dp.nextResourcePrice`).
    ///
    /// **CRITICAL CONSENSUS RULE**: Uses Euclidean [`Integer::div_floor`] (matching Go
    /// `(*big.Int).Div`) rather than truncated `/` (`Quo`). Whenever `used_plasma < target_plasma`,
    /// the numerator is negative and `div_floor` floors toward `-∞`.
    pub fn next_resource_price(
        &self,
        current_price: u64,
        used_plasma: u64,
        target_plasma: u64,
    ) -> u64 {
        if used_plasma == target_plasma {
            return current_price;
        }
        assert!(
            target_plasma != 0 && self.config.price_change_denominator != 0,
            "division by zero: target_plasma ({target_plasma}) and price_change_denominator ({}) must be non-zero",
            self.config.price_change_denominator
        );

        let current_price_big = BigInt::from(current_price);
        let used_plasma_big = BigInt::from(used_plasma);
        let target_plasma_big = BigInt::from(target_plasma);

        // change = currentPrice * (usedPlasma - targetPlasma) / targetPlasma / priceChangeDenominator
        let mut num = (used_plasma_big - &target_plasma_big) * &current_price_big;
        num = num.div_floor(&target_plasma_big);
        let denom = BigInt::from(u64::from(self.config.price_change_denominator));
        let change = num.div_floor(&denom);

        let mut next_price_big = &current_price_big + change;

        // maxNextPrice = currentPrice * (percent + 100) / 100
        let max_pct = BigInt::from(i64::from(self.config.max_price_change_percent) + 100);
        let max_next_price = (&current_price_big * max_pct).div_floor(&BIG_100);
        if next_price_big > max_next_price {
            next_price_big = max_next_price;
        }

        // minNextPrice = currentPrice * (100 - percent) / 100
        let min_pct = BigInt::from(100 - i64::from(self.config.max_price_change_percent));
        let min_next_price = (&current_price_big * min_pct).div_floor(&BIG_100);
        if next_price_big < min_next_price {
            next_price_big = min_next_price;
        }

        // absolute floor applied last
        let min_resource_price_big = BigInt::from(MIN_RESOURCE_PRICE);
        if next_price_big < min_resource_price_big {
            next_price_big = min_resource_price_big;
        }

        big_int_to_u64_truncating(&next_price_big)
    }

    /// Attributes `block.base_plasma` between fused plasma and proof-of-work plasma weighted by
    /// the opposite resource's price (`dp.ComputeBasePlasma`).
    ///
    /// Blocks sent by embedded contract addresses are exempt and yield `(0, 0)`.
    pub fn compute_base_plasma(&self, block: &AccountBlock) -> BasePlasma {
        if is_embedded_address(block.address) {
            return BasePlasma::new(0, 0);
        }

        if block.difficulty == 0 {
            return BasePlasma::new(block.base_plasma, 0);
        } else if block.fused_plasma == 0 {
            return BasePlasma::new(0, block.base_plasma);
        }

        let base_plasma_big = BigInt::from(block.base_plasma);
        let fusion_price_big = BigInt::from(self.fusion_price);
        let work_price_big = BigInt::from(self.work_price);

        // f = block.FusedPlasma * dp.workPrice
        let f = BigInt::from(block.fused_plasma) * work_price_big;

        // p = DifficultyToPlasma(block.Difficulty) * dp.fusionPrice
        let p = BigInt::from(difficulty_to_plasma(block.difficulty)) * fusion_price_big;

        // fusedBasePlasma = f * block.BasePlasma / (f + p)
        let denom = &f + p;
        assert!(
            !denom.is_zero(),
            "division by zero: fusion_price ({}) and work_price ({}) produced zero denominator",
            self.fusion_price,
            self.work_price
        );
        let fused_base_plasma = (f * &base_plasma_big).div_floor(&denom);
        let pow_base_plasma = base_plasma_big - &fused_base_plasma;

        BasePlasma::new(
            big_int_to_u64_truncating(&fused_base_plasma),
            big_int_to_u64_truncating(&pow_base_plasma),
        )
    }

    /// Sums [`DynamicPlasma::compute_base_plasma`] across all `blocks`
    /// (`dp.ComputeTotalBasePlasma`).
    pub fn compute_total_base_plasma<B: Borrow<AccountBlock>>(
        &self,
        blocks: impl IntoIterator<Item = B>,
    ) -> BasePlasma {
        let mut total = BasePlasma::new(0, 0);
        for block in blocks {
            total.add(self.compute_base_plasma(block.borrow()));
        }
        total
    }

    /// Reports whether `block` pays at least the current minimum floor price (`dp.ValidPrice`).
    ///
    /// Blocks sent by embedded addresses are exempt and always return `true`. The integer floor
    /// `floor(ACCOUNT_BLOCK_BASE_PLASMA * fusion_price / PRICE_SCALE_FACTOR)` is truncated before
    /// cross-multiplying, matching Go `dp/dp.go:209-220` verbatim.
    pub fn valid_price(&self, block: &AccountBlock) -> bool {
        if is_embedded_address(block.address) {
            return true;
        }

        let base_unit = BigInt::from(ACCOUNT_BLOCK_BASE_PLASMA);
        let scale = BigInt::from(PRICE_SCALE_FACTOR);

        let floor = (&base_unit * BigInt::from(self.fusion_price)).div_floor(&scale)
            * BigInt::from(self.work_price)
            * BigInt::from(block.base_plasma);

        let value = self.price_value(block) * base_unit;

        value >= floor
    }

    /// Computes `block.fused_plasma * work_price + difficulty_to_plasma(block.difficulty) * fusion_price`
    /// in arbitrary precision (`dp.priceValue`).
    fn price_value(&self, block: &AccountBlock) -> BigInt {
        BigInt::from(block.fused_plasma) * BigInt::from(self.work_price)
            + BigInt::from(difficulty_to_plasma(block.difficulty)) * BigInt::from(self.fusion_price)
    }

    /// Compares two blocks' price per unit of base plasma (`dp.HigherPrice`).
    ///
    /// - Returns `Ok(())` when `a` pays strictly more than `b`.
    /// - Returns `Err(DpError::BlockPriceSame)` when equal (callers break ties by hash).
    /// - Returns `Err(DpError::BlockPriceWorse)` when `a` pays less than `b`.
    pub fn higher_price(&self, a: &AccountBlock, b: &AccountBlock) -> Result<(), DpError> {
        let a_ratio = self.price_value(a) * BigInt::from(b.base_plasma);
        let b_ratio = self.price_value(b) * BigInt::from(a.base_plasma);

        match a_ratio.cmp(&b_ratio) {
            Ordering::Less => Err(DpError::BlockPriceWorse),
            Ordering::Equal => Err(DpError::BlockPriceSame),
            Ordering::Greater => Ok(()),
        }
    }
}

/// Convenience constructor matching Go `dp.NewDynamicPlasma`.
#[inline]
pub const fn new_dynamic_plasma(context: &Momentum, config: PlasmaVariables) -> DynamicPlasma {
    DynamicPlasma::new(context, config)
}

/// Returns the per-momentum contract-block cap implied by `config` (`dp.MaxContractBlocks`).
#[inline]
pub const fn max_contract_blocks(config: &PlasmaVariables) -> u64 {
    config.max_base_plasma_in_momentum / EMBEDDED_SIMPLE_PLASMA
}

/// Post-Dynamic-Plasma conversion from required PoW plasma to difficulty
/// (`dp.GetDifficultyForPlasma`), returning [`VmError::ForbiddenParam`] above
/// [`MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK`].
#[inline]
pub fn get_difficulty_for_plasma(required_plasma: u64) -> Result<u64, VmError> {
    if required_plasma > MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK {
        return Err(VmError::ForbiddenParam);
    }
    if required_plasma == 0 {
        return Ok(0);
    }
    Ok(required_plasma * POW_DIFFICULTY_PER_PLASMA)
}

/// Post-Dynamic-Plasma conversion from PoW difficulty to plasma (`dp.DifficultyToPlasma`),
/// capped at [`MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK`].
#[inline]
pub const fn difficulty_to_plasma(difficulty: u64) -> u64 {
    if difficulty == 0 {
        return 0;
    }
    if difficulty > MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK {
        return MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK;
    }
    difficulty / POW_DIFFICULTY_PER_PLASMA
}

/// Post-Dynamic-Plasma conversion from fused QSR (in smallest units) to plasma capacity
/// (`dp.FusedAmountToPlasma`), capped at [`MAX_FUSION_PLASMA_FOR_ACCOUNT`]. Non-positive amounts
/// yield `0`.
pub fn fused_amount_to_plasma(amount: &BigInt) -> u64 {
    if amount.sign() != Sign::Plus {
        return 0;
    }
    if amount >= &*MAX_FUSED_AMOUNT_FOR_ACCOUNT_BIG {
        return MAX_FUSION_PLASMA_FOR_ACCOUNT;
    }
    let num_units = big_int_to_u64_truncating(amount) / COST_PER_FUSION_UNIT;
    num_units * PLASMA_PER_FUSION_UNIT
}

/// Nil-safe variant of [`fused_amount_to_plasma`] treating `None` identically to Go `nil` (`0`).
#[inline]
pub fn fused_amount_to_plasma_opt(amount: Option<&BigInt>) -> u64 {
    match amount {
        Some(a) => fused_amount_to_plasma(a),
        None => 0,
    }
}

/// Pre-Dynamic-Plasma conversion helpers matching Go `vm/plasma.go:25-70` (using the pre-spork
/// caps in `zenon_abi::constants`).
pub mod pre_dp {
    use num_bigint::{BigInt, Sign};
    use zenon_abi::constants::{
        VmError, COST_PER_FUSION_UNIT, MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK,
        MAX_FUSION_PLASMA_FOR_ACCOUNT, MAX_FUSSED_AMOUNT_FOR_ACCOUNT_BIG,
        MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK, PLASMA_PER_FUSION_UNIT, POW_DIFFICULTY_PER_PLASMA,
    };
    use zenon_common::bytes::big_int_to_u64_truncating;

    /// Pre-Dynamic-Plasma conversion from required PoW plasma to difficulty
    /// (`vm.GetDifficultyForPlasma`), returning [`VmError::ForbiddenParam`] above
    /// `zenon_abi::constants::MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK` (`94_500`).
    #[inline]
    pub fn get_difficulty_for_plasma(required_plasma: u64) -> Result<u64, VmError> {
        if required_plasma > MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK {
            return Err(VmError::ForbiddenParam);
        }
        if required_plasma == 0 {
            return Ok(0);
        }
        Ok(required_plasma * POW_DIFFICULTY_PER_PLASMA)
    }

    /// Pre-Dynamic-Plasma conversion from PoW difficulty to plasma (`vm.DifficultyToPlasma`),
    /// capped at `94_500`.
    #[inline]
    pub const fn difficulty_to_plasma(difficulty: u64) -> u64 {
        if difficulty == 0 {
            return 0;
        }
        if difficulty > MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK {
            return MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK;
        }
        difficulty / POW_DIFFICULTY_PER_PLASMA
    }

    /// Pre-Dynamic-Plasma conversion from fused QSR (smallest units) to plasma capacity
    /// (`vm.FussedAmountToPlasma`), capped at `10_500_000`. Non-positive amounts yield `0`.
    pub fn fused_amount_to_plasma(amount: &BigInt) -> u64 {
        if amount.sign() != Sign::Plus {
            return 0;
        }
        if amount >= &*MAX_FUSSED_AMOUNT_FOR_ACCOUNT_BIG {
            return MAX_FUSION_PLASMA_FOR_ACCOUNT;
        }
        let num_units = big_int_to_u64_truncating(amount) / COST_PER_FUSION_UNIT;
        num_units * PLASMA_PER_FUSION_UNIT
    }

    /// Nil-safe variant of [`fused_amount_to_plasma`] treating `None` identically to Go `nil` (`0`).
    #[inline]
    pub fn fused_amount_to_plasma_opt(amount: Option<&BigInt>) -> u64 {
        match amount {
            Some(a) => fused_amount_to_plasma(a),
            None => 0,
        }
    }
}

/// Computes the base plasma of a send to an embedded contract once `DynamicPlasmaSpork` is
/// enforced (`vm.EmbeddedSendBasePlasma`): `tier` plus `AB_BYTE_DATA_PLASMA` (`68`) for every
/// argument byte past the 4-byte ABI selector, rejecting payloads over [`MAX_DATA_LENGTH`]
/// (`16_384`) with [`BasePlasmaError::DataTooBig`].
pub fn embedded_send_base_plasma(tier: u64, data_len: usize) -> Result<u64, BasePlasmaError> {
    if data_len > MAX_DATA_LENGTH {
        return Err(BasePlasmaError::DataTooBig);
    }
    if data_len <= EMBEDDED_SELECTOR_LENGTH {
        return Ok(tier);
    }
    let arg_bytes = (data_len - EMBEDDED_SELECTOR_LENGTH) as u64;
    Ok(tier.wrapping_add(arg_bytes.wrapping_mul(AB_BYTE_DATA_PLASMA)))
}

/// Pure base-plasma calculation for an [`AccountBlock`] matching Go
/// `vm.GetBasePlasmaForAccountBlock`.
///
/// `resolve_embedded_tier` resolves `(block.to_address, &block.data)` to the embedded method's
/// plasma tier (returning `Err(VmError::NotContractAddress)` for non-contract destinations,
/// `Err(VmError::ContractDoesntExist)` / `Err(VmError::ContractMethodNotFound)` for invalid
/// contract calls, or `Ok(tier)`).
pub fn get_base_plasma_for_account_block<F>(
    block: &AccountBlock,
    dp_enforced: bool,
    resolve_embedded_tier: F,
) -> Result<u64, BasePlasmaError>
where
    F: FnOnce(Address, &[u8]) -> Result<u64, VmError>,
{
    if is_embedded_address(block.address) {
        return Ok(0);
    }
    if block.is_receive_block() {
        return Ok(ACCOUNT_BLOCK_BASE_PLASMA);
    }
    match resolve_embedded_tier(block.to_address, &block.data) {
        Err(VmError::NotContractAddress) => {
            if block.data.len() > MAX_DATA_LENGTH {
                return Err(BasePlasmaError::DataTooBig);
            }
            Ok((block.data.len() as u64) * AB_BYTE_DATA_PLASMA + ACCOUNT_BLOCK_BASE_PLASMA)
        }
        Err(err) => Err(BasePlasmaError::Vm(err)),
        Ok(tier) => {
            if dp_enforced {
                embedded_send_base_plasma(tier, block.data.len())
            } else {
                Ok(tier)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_common::types::PLASMA_CONTRACT;

    /// Port of Go `TestNextFusionPrice`.
    #[test]
    fn next_fusion_price_steps() {
        let config = PlasmaVariables {
            max_base_plasma_in_momentum: 4_200_000,
            fused_plasma_target: 1_050_000,
            pow_plasma_target: 0,
            max_price_change_percent: 10,
            price_change_denominator: 20,
        };
        let dp = DynamicPlasma::with_prices(1_000, 0, config);

        assert_eq!(dp.next_fusion_price(0), 1_000);
        assert_eq!(dp.next_fusion_price(21_000 * 50), 1_000);
        assert_eq!(dp.next_fusion_price(21_000 * 100), 1_050);
        assert_eq!(dp.next_fusion_price(21_000 * 150), 1_100);
        assert_eq!(dp.next_fusion_price(21_000 * 200), 1_100);

        let dp = DynamicPlasma::with_prices(2_000, 0, config);
        assert_eq!(dp.next_fusion_price(0), 1_900);
        assert_eq!(dp.next_fusion_price(21_000 * 50), 2_000);
        assert_eq!(dp.next_fusion_price(21_000 * 100), 2_100);
        assert_eq!(dp.next_fusion_price(21_000 * 150), 2_200);
        assert_eq!(dp.next_fusion_price(21_000 * 200), 2_200);
    }

    /// Port of Go `TestNextWorkPrice`.
    #[test]
    fn next_work_price_steps() {
        let config = PlasmaVariables {
            max_base_plasma_in_momentum: 4_200_000,
            fused_plasma_target: 0,
            pow_plasma_target: 1_050_000,
            max_price_change_percent: 10,
            price_change_denominator: 20,
        };
        let dp = DynamicPlasma::with_prices(0, 1_000, config);

        assert_eq!(dp.next_work_price(0), 1_000);
        assert_eq!(dp.next_work_price(21_000 * 50), 1_000);
        assert_eq!(dp.next_work_price(21_000 * 100), 1_050);
        assert_eq!(dp.next_work_price(21_000 * 150), 1_100);
        assert_eq!(dp.next_work_price(21_000 * 200), 1_100);

        let dp = DynamicPlasma::with_prices(0, 2_000, config);
        assert_eq!(dp.next_work_price(0), 1_900);
        assert_eq!(dp.next_work_price(21_000 * 50), 2_000);
        assert_eq!(dp.next_work_price(21_000 * 100), 2_100);
        assert_eq!(dp.next_work_price(21_000 * 150), 2_200);
        assert_eq!(dp.next_work_price(21_000 * 200), 2_200);
    }

    /// Explicitly verifies Euclidean `div_floor` vs truncated `/` (`Quo`) on negative dividends.
    #[test]
    fn next_resource_price_uses_euclidean_div_floor_on_negative_delta() {
        let config = PlasmaVariables::defaults();
        // (-10500 * 5000) / 1050000 = -50; div_floor(-50, 20) = -3 -> 5000 - 3 = 4997
        // (truncating -50 / 20 = -2 would erroneously give 4998!)
        let dp = DynamicPlasma::with_prices(10_000, 5_000, config);
        assert_eq!(dp.next_work_price(1_050_000 - 10_500), 4_997);

        // (-1050000 * 1623) / 1050000 = -1623; div_floor(-1623, 20) = -82 -> 1623 - 82 = 1541
        // (truncating -1623 / 20 = -81 would erroneously give 1542!)
        let dp2 = DynamicPlasma::with_prices(2_591, 1_623, config);
        assert_eq!(dp2.next_fusion_price(0), 2_461);
        assert_eq!(dp2.next_work_price(0), 1_541);
    }

    /// Port of Go `TestNextResourcePrice_NoOverflowAtHighCurrentPrice`.
    #[test]
    fn next_resource_price_no_overflow_at_high_current_price() {
        let config = PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: 1_000,
            pow_plasma_target: 0,
            max_price_change_percent: 100,
            price_change_denominator: 1,
        };
        let current_price = 1u64 << 62;
        let dp = DynamicPlasma::with_prices(current_price, 0, config);

        let got = dp.next_fusion_price(2_000);
        assert_eq!(got, current_price * 2);
    }

    /// Port of Go `TestNextResourcePrice_PercentClampAppliesBeforeAbsoluteFloor`.
    #[test]
    fn next_resource_price_percent_clamp_applies_before_absolute_floor() {
        let config = PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: 1_000,
            pow_plasma_target: 0,
            max_price_change_percent: 10,
            price_change_denominator: 1,
        };
        let current_price = 1_000_000u64;
        let dp = DynamicPlasma::with_prices(current_price, 0, config);

        let got = dp.next_fusion_price(0);
        assert_eq!(got, current_price * 90 / 100);
    }

    /// Port of Go `TestHigherBlockPrice`.
    #[test]
    fn higher_block_price() {
        let dp = DynamicPlasma::with_prices(1_241, 1_052, PlasmaVariables::defaults());
        let a = AccountBlock {
            fused_plasma: 21_001 * dp.fusion_price() / PRICE_SCALE_FACTOR,
            difficulty: 0,
            base_plasma: 21_000,
            ..Default::default()
        };
        let difficulty =
            get_difficulty_for_plasma(21_000 * dp.work_price() / PRICE_SCALE_FACTOR).unwrap();
        let b = AccountBlock {
            fused_plasma: 0,
            difficulty,
            base_plasma: 21_000,
            ..Default::default()
        };
        assert_eq!(dp.higher_price(&a, &b), Ok(()));
    }

    /// Port of Go `TestSameBlockPrice`.
    #[test]
    fn same_block_price() {
        let dp = DynamicPlasma::with_prices(1_156, 1_999, PlasmaVariables::defaults());
        let a = AccountBlock {
            fused_plasma: 21_000 * dp.fusion_price() / PRICE_SCALE_FACTOR,
            difficulty: 0,
            base_plasma: 21_000,
            ..Default::default()
        };
        let difficulty =
            get_difficulty_for_plasma(42_000 * dp.work_price() / PRICE_SCALE_FACTOR).unwrap();
        let b = AccountBlock {
            fused_plasma: 0,
            difficulty,
            base_plasma: 42_000,
            ..Default::default()
        };
        assert_eq!(dp.higher_price(&a, &b), Err(ERR_BLOCK_PRICE_SAME));
    }

    /// Port of Go `TestWorseBlockPrice`.
    #[test]
    fn worse_block_price() {
        let dp = DynamicPlasma::with_prices(1_200, 1_200, PlasmaVariables::defaults());
        let a = AccountBlock {
            fused_plasma: 21_000,
            difficulty: 0,
            base_plasma: 21_000,
            ..Default::default()
        };
        let difficulty = get_difficulty_for_plasma(42_001).unwrap();
        let b = AccountBlock {
            fused_plasma: 0,
            difficulty,
            base_plasma: 42_000,
            ..Default::default()
        };
        assert_eq!(dp.higher_price(&a, &b), Err(ERR_BLOCK_PRICE_WORSE));
    }

    /// Port of Go `TestValidPrice`.
    #[test]
    fn valid_price_at_and_below_minimum() {
        let dp = DynamicPlasma::with_prices(1_000, 1_000, PlasmaVariables::defaults());

        let at_minimum = AccountBlock {
            fused_plasma: ACCOUNT_BLOCK_BASE_PLASMA * dp.fusion_price() / PRICE_SCALE_FACTOR,
            difficulty: 0,
            base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            ..Default::default()
        };
        assert!(dp.valid_price(&at_minimum));

        let below_minimum = AccountBlock {
            fused_plasma: at_minimum.fused_plasma - 1,
            difficulty: 0,
            base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            ..Default::default()
        };
        assert!(!dp.valid_price(&below_minimum));
    }

    /// Port of Go `TestValidPrice_ExtremeFusionPriceHoldsTheFloor`.
    #[test]
    fn valid_price_extreme_fusion_price_holds_the_floor() {
        const EXTREME_FUSION_PRICE: u64 = 1u64 << 61;
        let dp =
            DynamicPlasma::with_prices(EXTREME_FUSION_PRICE, 1_000, PlasmaVariables::defaults());

        let free_block = AccountBlock {
            fused_plasma: 0,
            difficulty: 0,
            base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            ..Default::default()
        };
        assert!(!dp.valid_price(&free_block));

        let below_floor = get_difficulty_for_plasma(10_000).unwrap();
        let below_floor_block = AccountBlock {
            fused_plasma: 0,
            difficulty: below_floor,
            base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            ..Default::default()
        };
        assert!(!dp.valid_price(&below_floor_block));

        let at_floor = get_difficulty_for_plasma(21_000).unwrap();
        let at_floor_block = AccountBlock {
            fused_plasma: 0,
            difficulty: at_floor,
            base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            ..Default::default()
        };
        assert!(dp.valid_price(&at_floor_block));
    }

    /// Port of Go `TestComputeBasePlasma_WeightsByOppositeResourcePrice`.
    #[test]
    fn compute_base_plasma_weights_by_opposite_resource_price() {
        let dp = DynamicPlasma::with_prices(2_000, 1_000, PlasmaVariables::defaults());
        let difficulty = get_difficulty_for_plasma(10_000).unwrap();
        let block = AccountBlock {
            fused_plasma: 10_000,
            difficulty,
            base_plasma: 930,
            ..Default::default()
        };

        let result = dp.compute_base_plasma(&block);
        assert_eq!(result.fusion, 310);
        assert_eq!(result.pow, 620);
    }

    /// Port of Go `TestTotalBasePlasma`.
    #[test]
    fn total_base_plasma() {
        let dp = DynamicPlasma::with_prices(1_000, 1_000, PlasmaVariables::defaults());
        let a = AccountBlock {
            fused_plasma: 42_000,
            difficulty: 0,
            base_plasma: 21_000,
            ..Default::default()
        };
        let b = AccountBlock {
            fused_plasma: 21_000,
            difficulty: get_difficulty_for_plasma(21_000).unwrap(),
            base_plasma: 42_000,
            ..Default::default()
        };
        let result = dp.compute_total_base_plasma([&a, &b]);
        assert_eq!(result.fusion, 42_000);
        assert_eq!(result.pow, 21_000);
        assert_eq!(result.total(), a.base_plasma + b.base_plasma);

        let dp = DynamicPlasma::with_prices(1_200, 1_200, PlasmaVariables::defaults());
        let a = AccountBlock {
            fused_plasma: 30_000,
            difficulty: 0,
            base_plasma: 21_000,
            ..Default::default()
        };
        let b = AccountBlock {
            fused_plasma: 1_000,
            difficulty: get_difficulty_for_plasma(50_000).unwrap(),
            base_plasma: 42_000,
            ..Default::default()
        };
        let result = dp.compute_total_base_plasma(&[a.clone(), b.clone()]);
        assert_eq!(result.fusion, 21_823);
        assert_eq!(result.pow, 41_177);
        assert_eq!(result.total(), a.base_plasma + b.base_plasma);
    }

    /// Port of Go `vm/plasma_embedded_test.go` (`TestEmbeddedSendBasePlasma`).
    #[test]
    fn embedded_send_base_plasma_bounds() {
        let tier = EMBEDDED_SIMPLE_PLASMA;
        let cases: [(usize, Result<u64, BasePlasmaError>); 6] = [
            (0, Ok(tier)),
            (4, Ok(tier)),
            (5, Ok(tier + AB_BYTE_DATA_PLASMA)),
            (4 + 32, Ok(tier + 32 * AB_BYTE_DATA_PLASMA)),
            (
                MAX_DATA_LENGTH,
                Ok(tier + ((MAX_DATA_LENGTH - 4) as u64) * AB_BYTE_DATA_PLASMA),
            ),
            (MAX_DATA_LENGTH + 1, Err(BasePlasmaError::DataTooBig)),
        ];
        for (data_len, want) in cases {
            assert_eq!(
                embedded_send_base_plasma(tier, data_len),
                want,
                "data_len={data_len}"
            );
        }
    }

    #[test]
    fn new_dynamic_plasma_version_gating_and_params() {
        let params = ProtocolParams::alphanet();
        let v1 = Momentum {
            version: 1,
            next_fusion_price: 9_999,
            next_work_price: 8_888,
            ..Default::default()
        };
        let dp_v1 = DynamicPlasma::new_with_params(&v1, &params);
        assert_eq!(dp_v1.fusion_price(), MIN_RESOURCE_PRICE);
        assert_eq!(dp_v1.work_price(), MIN_RESOURCE_PRICE);
        assert_eq!(dp_v1.max_contract_blocks_in_momentum(), 80);

        let v2 = Momentum {
            version: DYNAMIC_PLASMA_MOMENTUM_VERSION,
            next_fusion_price: 2_500,
            next_work_price: 3_500,
            ..Default::default()
        };
        let dp_v2 = new_dynamic_plasma(&v2, PlasmaVariables::defaults_from_params(&params));
        assert_eq!(dp_v2.fusion_price(), 2_500);
        assert_eq!(dp_v2.work_price(), 3_500);

        // Embedded sender exempt from both valid_price and compute_base_plasma.
        let emb_block = AccountBlock {
            address: PLASMA_CONTRACT,
            base_plasma: 52_500,
            ..Default::default()
        };
        assert!(dp_v2.valid_price(&emb_block));
        assert_eq!(dp_v2.compute_base_plasma(&emb_block), BasePlasma::new(0, 0));
    }

    #[test]
    fn conversion_helpers_edge_cases() {
        assert_eq!(fused_amount_to_plasma_opt(None), 0);
        assert_eq!(pre_dp::fused_amount_to_plasma_opt(None), 0);
        assert_eq!(fused_amount_to_plasma(&BigInt::from(-100_000_000i64)), 0);
        assert_eq!(
            pre_dp::fused_amount_to_plasma(&BigInt::from(-100_000_000i64)),
            0
        );
        assert_eq!(
            get_difficulty_for_plasma(MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK + 1),
            Err(VmError::ForbiddenParam)
        );
        assert_eq!(
            pre_dp::get_difficulty_for_plasma(
                zenon_abi::constants::MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK + 1
            ),
            Err(VmError::ForbiddenParam)
        );
    }

    #[test]
    fn base_plasma_and_edge_branches() {
        let dp = DynamicPlasma::with_prices(2_000, 1_500, PlasmaVariables::defaults());

        // difficulty == 0 attributes 100% to fusion even if fused_plasma == 0 (matches Go).
        let zero_both = AccountBlock {
            base_plasma: 21_000,
            fused_plasma: 0,
            difficulty: 0,
            ..Default::default()
        };
        assert_eq!(
            dp.compute_base_plasma(&zero_both),
            BasePlasma::new(21_000, 0)
        );

        // Non-zero difficulty below 1500 (0 PoW plasma) combined with fused_plasma attributes 100% to fusion.
        let sub_unit_pow = AccountBlock {
            base_plasma: 21_000,
            fused_plasma: 42_000,
            difficulty: 1_499,
            ..Default::default()
        };
        assert_eq!(
            dp.compute_base_plasma(&sub_unit_pow),
            BasePlasma::new(21_000, 0)
        );

        // get_base_plasma_for_account_block propagates contract/method lookup errors.
        let send_to_unknown = AccountBlock {
            block_type: zenon_nom::BLOCK_TYPE_USER_SEND,
            to_address: PLASMA_CONTRACT,
            data: vec![0xde, 0xad, 0xbe, 0xef],
            ..Default::default()
        };
        assert_eq!(
            get_base_plasma_for_account_block(&send_to_unknown, true, |_, _| Err(
                VmError::ContractMethodNotFound
            )),
            Err(BasePlasmaError::Vm(VmError::ContractMethodNotFound))
        );
        assert_eq!(
            get_base_plasma_for_account_block(&send_to_unknown, false, |_, _| Err(
                VmError::ContractDoesntExist
            )),
            Err(BasePlasmaError::Vm(VmError::ContractDoesntExist))
        );
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn next_resource_price_panics_on_zero_target() {
        let zero_target_cfg = PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: 0,
            pow_plasma_target: 0,
            max_price_change_percent: 10,
            price_change_denominator: 20,
        };
        let dp = DynamicPlasma::with_prices(2_500, 3_000, zero_target_cfg);
        let _ = dp.next_fusion_price(21_000);
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn next_resource_price_panics_on_zero_denominator() {
        let zero_denom_cfg = PlasmaVariables {
            max_base_plasma_in_momentum: 4_200_000,
            fused_plasma_target: 1_050_000,
            pow_plasma_target: 1_050_000,
            max_price_change_percent: 10,
            price_change_denominator: 0,
        };
        let dp = DynamicPlasma::with_prices(4_000, 1_000, zero_denom_cfg);
        let _ = dp.next_fusion_price(0);
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn compute_base_plasma_panics_on_zero_prices() {
        let mixed_block = AccountBlock {
            base_plasma: 21_000,
            fused_plasma: 10_000,
            difficulty: 31_500_000,
            ..Default::default()
        };
        let dp = DynamicPlasma::with_prices(0, 0, PlasmaVariables::defaults());
        let _ = dp.compute_base_plasma(&mixed_block);
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn compute_base_plasma_panics_on_sub_unit_difficulty_with_zero_work_price() {
        let sub_unit_block = AccountBlock {
            base_plasma: 21_000,
            fused_plasma: 10_000,
            difficulty: POW_DIFFICULTY_PER_PLASMA - 1,
            ..Default::default()
        };
        let dp = DynamicPlasma::with_prices(1_000, 0, PlasmaVariables::defaults());
        let _ = dp.compute_base_plasma(&sub_unit_block);
    }

    #[test]
    fn degenerate_wraparound_and_boundary_inputs() {
        // When used_plasma == target_plasma (even at 0 == 0), Go returns current_price before dividing.
        let zero_cfg = PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: 0,
            pow_plasma_target: 0,
            max_price_change_percent: 10,
            price_change_denominator: 0,
        };
        let dp_zero = DynamicPlasma::with_prices(2_500, 3_000, zero_cfg);
        assert_eq!(dp_zero.next_fusion_price(0), 2_500);
        assert_eq!(dp_zero.next_work_price(0), 3_000);

        // embedded_send_base_plasma wraps modularly near u64::MAX (matching Go uint64).
        assert_eq!(
            embedded_send_base_plasma(u64::MAX, 5),
            Ok(u64::MAX.wrapping_add(AB_BYTE_DATA_PLASMA))
        );
        assert_eq!(
            embedded_send_base_plasma(u64::MAX, MAX_DATA_LENGTH),
            Ok(u64::MAX.wrapping_add(((MAX_DATA_LENGTH - 4) as u64) * AB_BYTE_DATA_PLASMA))
        );
        assert_eq!(
            embedded_send_base_plasma(u64::MAX, MAX_DATA_LENGTH + 1),
            Err(BasePlasmaError::DataTooBig)
        );

        // i64::MIN and AccountBlock::default() edge cases.
        assert_eq!(fused_amount_to_plasma(&BigInt::from(i64::MIN)), 0);
        assert_eq!(pre_dp::fused_amount_to_plasma(&BigInt::from(i64::MIN)), 0);
        assert_eq!(
            difficulty_to_plasma(i64::MIN as u64),
            MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK
        );
        assert_eq!(
            pre_dp::difficulty_to_plasma(i64::MIN as u64),
            zenon_abi::constants::MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK
        );
        let dp_i64_min_u64 = DynamicPlasma::with_prices(
            i64::MIN as u64,
            i64::MIN as u64,
            PlasmaVariables::defaults(),
        );
        assert!(dp_i64_min_u64.next_fusion_price(0) < i64::MIN as u64);
        assert!(dp_i64_min_u64.next_work_price(u64::MAX) > i64::MIN as u64);

        let dp_zero_prices = DynamicPlasma::with_prices(0, 0, PlasmaVariables::defaults());
        let default_block = AccountBlock::default();
        assert_eq!(
            dp_zero_prices.compute_base_plasma(&default_block),
            BasePlasma::new(0, 0)
        );
        assert!(dp_zero_prices.valid_price(&default_block));
        assert_eq!(
            dp_zero_prices.higher_price(&default_block, &default_block),
            Err(ERR_BLOCK_PRICE_SAME)
        );
        assert_eq!(
            get_base_plasma_for_account_block(&default_block, true, |_, _| Err(
                VmError::NotContractAddress
            )),
            Ok(ACCOUNT_BLOCK_BASE_PLASMA)
        );
    }
}
