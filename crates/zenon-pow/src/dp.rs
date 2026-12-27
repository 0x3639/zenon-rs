//! Dynamic Plasma resource pricing, conversion bounds, and base-plasma attribution.
//!
//! 1:1 mechanical port of Go `dp/dp.go` (preserving exact Euclidean `I512::floor_div` division on
//! negative dividends in [`DynamicPlasma::next_resource_price`]), plus the pure pre-DP conversion
//! and base-plasma calculation helpers from Go `vm/plasma.go`, using stack-only `U256`/`U512`/
//! `I512` arithmetic with zero heap allocations.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt;

use zenon_abi::constants::{
    VmError, AB_BYTE_DATA_PLASMA, ACCOUNT_BLOCK_BASE_PLASMA, COST_PER_FUSION_UNIT,
    EMBEDDED_SIMPLE_PLASMA, MAX_DATA_LENGTH, PLASMA_PER_FUSION_UNIT, POW_DIFFICULTY_PER_PLASMA,
};
use zenon_abi::definition::PlasmaVariables;
use zenon_common::define_error;
use zenon_common::math::{I512, U256, U512};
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

/// [`MAX_FUSED_AMOUNT_FOR_ACCOUNT`] as a compile-time stack [`U256`].
pub const MAX_FUSED_AMOUNT_FOR_ACCOUNT_BIG: U256 = U256::from_u64(MAX_FUSED_AMOUNT_FOR_ACCOUNT);

/// [`MAX_FUSION_PLASMA_FOR_ACCOUNT`] as a compile-time stack [`U256`].
pub const MAX_FUSION_PLASMA_FOR_ACCOUNT_BIG: U256 = U256::from_u64(MAX_FUSION_PLASMA_FOR_ACCOUNT);

define_error! {
    /// Sentinel errors returned by [`DynamicPlasma::higher_price`] matching Go `dp/dp.go`
    /// character-for-character.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum DpError {
        /// Returned when the first block pays a lower price per unit of base plasma than the second.
        BlockPriceWorse => "block price is smaller for current block",
        /// Returned when both blocks pay the same price; callers break the tie by hash.
        BlockPriceSame => "block price is the same for current block",
    }
}

/// Sentinel constant mirroring Go `dp.ErrBlockPriceWorse`.
pub const ERR_BLOCK_PRICE_WORSE: DpError = DpError::BlockPriceWorse;

/// Sentinel constant mirroring Go `dp.ErrBlockPriceSame`.
pub const ERR_BLOCK_PRICE_SAME: DpError = DpError::BlockPriceSame;

/// Errors returned by [`embedded_send_base_plasma`] and [`get_base_plasma_for_account_block`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BasePlasmaError {
    /// Account-block `data` exceeds [`MAX_DATA_LENGTH`] (`verifier.ErrABDataTooBig`).
    DataTooBig,
    /// Embedded-contract lookup error from `zenon-abi` / `zenon-vm` (transparent forwarding).
    Vm(VmError),
}

impl fmt::Display for BasePlasmaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DataTooBig => f.write_str("account-block data field is too big"),
            Self::Vm(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for BasePlasmaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::DataTooBig => None,
            Self::Vm(err) => err.source(),
        }
    }
}

impl From<VmError> for BasePlasmaError {
    #[inline]
    fn from(err: VmError) -> Self {
        Self::Vm(err)
    }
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
    /// (`dp.nextResourcePrice`, `docs/NUMERIC_BOUNDS.md` Sites #16–#25).
    ///
    /// **CRITICAL CONSENSUS RULE**: Uses Euclidean floor division (`i128::div_euclid` on the
    /// overflow-checked 128-bit fast path, falling back to exact [`I512::floor_div`] whenever
    /// `(used_plasma - target_plasma) * current_price` exceeds signed 128-bit range), matching
    /// Go `(*big.Int).Div` toward `-∞` rather than truncated `/` (`Quo`).
    ///
    /// A price past `u64::MAX` saturates, which parameters `SetVariables` accepts can bring about.
    /// A zero target or denominator, which it refuses, leaves the price unchanged.
    #[inline]
    pub fn next_resource_price(
        &self,
        current_price: u64,
        used_plasma: u64,
        target_plasma: u64,
    ) -> u64 {
        if used_plasma == target_plasma
            || target_plasma == 0
            || self.config.price_change_denominator == 0
        {
            return current_price;
        }

        let cur_i = i128::from(current_price);
        let delta_i = i128::from(used_plasma) - i128::from(target_plasma);
        if let Some(num) = delta_i.checked_mul(cur_i) {
            let step = num.div_euclid(i128::from(target_plasma));
            let change = step.div_euclid(i128::from(self.config.price_change_denominator));
            if let Some(mut next) = cur_i.checked_add(change) {
                let pct = i128::from(self.config.max_price_change_percent);
                // `cur_i * (100 ± pct)` is at most `355 * u64::MAX < 2^73 << 2^127`.
                let max_next = (cur_i * (pct + 100)).div_euclid(100);
                if next > max_next {
                    next = max_next;
                }
                let min_next = (cur_i * (100 - pct)).div_euclid(100);
                if next < min_next {
                    next = min_next;
                }
                let floor = i128::from(MIN_RESOURCE_PRICE);
                if next < floor {
                    next = floor;
                }
                // `next` is positive here, so the conversion only fails above `u64::MAX`.
                return u64::try_from(next).unwrap_or(u64::MAX);
            }
        }

        self.next_resource_price_i512(current_price, used_plasma, target_plasma)
    }

    /// Exact 512-bit signed fallback for [`Self::next_resource_price`] covering the 129-bit
    /// signed numerator range `[-2^128 + 2^64, +2^128 - 2^65]` (`docs/NUMERIC_BOUNDS.md` #16–#25).
    #[cold]
    fn next_resource_price_i512(
        &self,
        current_price: u64,
        used_plasma: u64,
        target_plasma: u64,
    ) -> u64 {
        let current = I512::from_u64(current_price);
        let target = I512::from_u64(target_plasma);
        let delta = I512::from_u64(used_plasma)
            .checked_sub(target)
            .expect("65b delta fits in I512");
        let num = delta
            .checked_mul(current)
            .expect("129b numerator fits in I512")
            .floor_div(target)
            .expect("target_plasma != 0");
        let denom = I512::from_u64(u64::from(self.config.price_change_denominator));
        let change = num.floor_div(denom).expect("price_change_denominator != 0");

        let mut next_price = current
            .checked_add(change)
            .expect("next_price fits in I512");

        let hundred = I512::from_u64(100);
        let max_pct = I512::from_i64(i64::from(self.config.max_price_change_percent) + 100);
        let max_next_price = current
            .checked_mul(max_pct)
            .expect("73b max_next fits in I512")
            .floor_div(hundred)
            .expect("100 != 0");
        if next_price > max_next_price {
            next_price = max_next_price;
        }

        let min_pct = I512::from_i64(100 - i64::from(self.config.max_price_change_percent));
        let min_next_price = current
            .checked_mul(min_pct)
            .expect("73b min_next fits in I512")
            .floor_div(hundred)
            .expect("100 != 0");
        if next_price < min_next_price {
            next_price = min_next_price;
        }

        let min_resource_price = I512::from_u64(MIN_RESOURCE_PRICE);
        if next_price < min_resource_price {
            next_price = min_resource_price;
        }

        next_price.min(I512::from_u64(u64::MAX)).low_u64()
    }

    /// Attributes `block.base_plasma` between fused plasma and proof-of-work plasma weighted by
    /// the opposite resource's price (`dp.ComputeBasePlasma`, `docs/NUMERIC_BOUNDS.md` #26–#33).
    ///
    /// Blocks sent by embedded contract addresses are exempt and yield `(0, 0)`. When the prices
    /// give both resources zero weight, all of it counts as proof-of-work plasma.
    pub fn compute_base_plasma(&self, block: &AccountBlock) -> BasePlasma {
        if is_embedded_address(block.address) {
            return BasePlasma::new(0, 0);
        }

        if block.difficulty == 0 {
            return BasePlasma::new(block.base_plasma, 0);
        } else if block.fused_plasma == 0 {
            return BasePlasma::new(0, block.base_plasma);
        }

        // f = block.FusedPlasma * dp.workPrice (<= 128b)
        let f = U256::from_u128(u128::from(block.fused_plasma) * u128::from(self.work_price));
        // p = DifficultyToPlasma(block.Difficulty) * dp.fusionPrice (<= 128b)
        let p = U256::from_u128(
            u128::from(difficulty_to_plasma(block.difficulty)) * u128::from(self.fusion_price),
        );

        // denom = f + p (<= 129b)
        let denom = f.checked_add(p).expect("129b denom fits in U256");
        if denom.is_zero() {
            return BasePlasma::new(0, block.base_plasma);
        }

        // fusedBasePlasma = f * block.BasePlasma / (f + p) (numerator <= 192b < 256b)
        let num = f
            .checked_mul_u64(block.base_plasma)
            .expect("192b numerator fits in U256");
        let (fused_base_plasma, _) = num.div_rem(denom);
        let fused = fused_base_plasma.low_u64();
        let pow = block.base_plasma - fused;

        BasePlasma::new(fused, pow)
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

    /// Reports whether `block` pays at least the current minimum floor price (`dp.ValidPrice`,
    /// `docs/NUMERIC_BOUNDS.md` #34–#41).
    ///
    /// Blocks sent by embedded addresses are exempt and always return `true`. The integer floor
    /// `floor(ACCOUNT_BLOCK_BASE_PLASMA * fusion_price / PRICE_SCALE_FACTOR)` is truncated before
    /// cross-multiplying, matching Go `dp/dp.go:209-220` verbatim.
    pub fn valid_price(&self, block: &AccountBlock) -> bool {
        if is_embedded_address(block.address) {
            return true;
        }

        // `21_000 * u64::MAX / 1_000 < 2^69 << 2^128`
        let floor_unit = (u128::from(ACCOUNT_BLOCK_BASE_PLASMA) * u128::from(self.fusion_price))
            / u128::from(PRICE_SCALE_FACTOR);
        let floor = U256::from_u128(floor_unit)
            .checked_mul_u64(self.work_price)
            .expect("133b floor fits in U256")
            .checked_mul_u64(block.base_plasma)
            .expect("197b floor fits in U256");

        let value = self
            .price_value(block)
            .checked_mul_u64(ACCOUNT_BLOCK_BASE_PLASMA)
            .expect("144b value fits in U256");

        value >= floor
    }

    /// Computes `block.fused_plasma * work_price + difficulty_to_plasma(block.difficulty) * fusion_price`
    /// in exact 129-bit stack [`U256`] (`dp.priceValue`).
    #[inline]
    fn price_value(&self, block: &AccountBlock) -> U256 {
        let f = U256::from_u128(u128::from(block.fused_plasma) * u128::from(self.work_price));
        let p = U256::from_u128(
            u128::from(difficulty_to_plasma(block.difficulty)) * u128::from(self.fusion_price),
        );
        f.checked_add(p).expect("129b price_value fits in U256")
    }

    /// Compares two blocks' price per unit of base plasma (`dp.HigherPrice`,
    /// `docs/NUMERIC_BOUNDS.md` #42–#43).
    ///
    /// - Returns `Ok(())` when `a` pays strictly more than `b`.
    /// - Returns `Err(DpError::BlockPriceSame)` when equal (callers break ties by hash).
    /// - Returns `Err(DpError::BlockPriceWorse)` when `a` pays less than `b`.
    pub fn higher_price(&self, a: &AccountBlock, b: &AccountBlock) -> Result<(), DpError> {
        let a_ratio = self
            .price_value(a)
            .checked_mul_u64(b.base_plasma)
            .expect("193b a_ratio fits in U256");
        let b_ratio = self
            .price_value(b)
            .checked_mul_u64(a.base_plasma)
            .expect("193b b_ratio fits in U256");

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
#[inline]
pub fn fused_amount_to_plasma(amount: &I512) -> u64 {
    if !amount.is_positive() {
        return 0;
    }
    if amount.mag >= U512::from_u64(MAX_FUSED_AMOUNT_FOR_ACCOUNT) {
        return MAX_FUSION_PLASMA_FOR_ACCOUNT;
    }
    let num_units = amount.low_u64() / COST_PER_FUSION_UNIT;
    num_units * PLASMA_PER_FUSION_UNIT
}

/// Nil-safe variant of [`fused_amount_to_plasma`] treating `None` identically to Go `nil` (`0`).
#[inline]
pub fn fused_amount_to_plasma_opt(amount: Option<&I512>) -> u64 {
    match amount {
        Some(a) => fused_amount_to_plasma(a),
        None => 0,
    }
}

/// Pre-Dynamic-Plasma conversion helpers matching Go `vm/plasma.go:25-70` (using the pre-spork
/// caps in `zenon_abi::constants`).
pub mod pre_dp {
    use zenon_abi::constants::{
        VmError, COST_PER_FUSION_UNIT, MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK,
        MAX_FUSION_PLASMA_FOR_ACCOUNT, MAX_FUSSED_AMOUNT_FOR_ACCOUNT,
        MAX_POW_PLASMA_FOR_ACCOUNT_BLOCK, PLASMA_PER_FUSION_UNIT, POW_DIFFICULTY_PER_PLASMA,
    };
    use zenon_common::math::{I512, U512};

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
    #[inline]
    pub fn fused_amount_to_plasma(amount: &I512) -> u64 {
        if !amount.is_positive() {
            return 0;
        }
        if amount.mag >= U512::from_u64(MAX_FUSSED_AMOUNT_FOR_ACCOUNT) {
            return MAX_FUSION_PLASMA_FOR_ACCOUNT;
        }
        let num_units = amount.low_u64() / COST_PER_FUSION_UNIT;
        num_units * PLASMA_PER_FUSION_UNIT
    }

    /// Nil-safe variant of [`fused_amount_to_plasma`] treating `None` identically to Go `nil` (`0`).
    #[inline]
    pub fn fused_amount_to_plasma_opt(amount: Option<&I512>) -> u64 {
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

/// The least base plasma that `block` of a user can have, whatever sporks are enforced
/// (`minUserBlockBasePlasma`). Takes no lookup, so that a block which cannot pay for it is refused
/// before anything else of it is checked.
pub fn min_base_plasma(block: &AccountBlock) -> u64 {
    if block.is_receive_block() {
        return ACCOUNT_BLOCK_BASE_PLASMA;
    }
    if is_embedded_address(block.to_address) {
        return EMBEDDED_SIMPLE_PLASMA;
    }
    // The verifier refuses more data.
    if block.data.len() > MAX_DATA_LENGTH {
        return ACCOUNT_BLOCK_BASE_PLASMA;
    }
    ACCOUNT_BLOCK_BASE_PLASMA + block.data.len() as u64 * AB_BYTE_DATA_PLASMA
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
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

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

    /// Explicitly verifies Euclidean `floor_div` vs truncated `/` (`Quo`) on negative dividends.
    #[test]
    fn next_resource_price_uses_euclidean_div_floor_on_negative_delta() {
        let config = PlasmaVariables::defaults();
        // (-10500 * 5000) / 1050000 = -50; floor_div(-50, 20) = -3 -> 5000 - 3 = 4997
        // (truncating -50 / 20 = -2 would erroneously give 4998!)
        let dp = DynamicPlasma::with_prices(10_000, 5_000, config);
        assert_eq!(dp.next_work_price(1_050_000 - 10_500), 4_997);

        // (-1050000 * 1623) / 1050000 = -1623; floor_div(-1623, 20) = -82 -> 1623 - 82 = 1541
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
        assert_eq!(fused_amount_to_plasma(&I512::from_i64(-100_000_000)), 0);
        assert_eq!(
            pre_dp::fused_amount_to_plasma(&I512::from_i64(-100_000_000)),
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

        // Verify exact Go display strings and Error::source() forwarding on define_error! types.
        use std::error::Error as StdError;
        assert_eq!(
            DpError::BlockPriceWorse.to_string(),
            "block price is smaller for current block"
        );
        assert_eq!(
            DpError::BlockPriceSame.to_string(),
            "block price is the same for current block"
        );
        assert!(DpError::BlockPriceWorse.source().is_none());
        assert_eq!(
            BasePlasmaError::DataTooBig.to_string(),
            "account-block data field is too big"
        );
        assert!(BasePlasmaError::DataTooBig.source().is_none());
        let vm_wrapped = BasePlasmaError::from(VmError::ContractMethodNotFound);
        assert_eq!(
            vm_wrapped.to_string(),
            VmError::ContractMethodNotFound.to_string()
        );
        // Transparent forwarding matches v1 `#[error(transparent)]`: forwards `err.source()` (`None`).
        assert!(vm_wrapped.source().is_none());
    }

    #[test]
    fn next_resource_price_keeps_price_on_zero_target() {
        let zero_target_cfg = PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: 0,
            pow_plasma_target: 0,
            max_price_change_percent: 10,
            price_change_denominator: 20,
        };
        let dp = DynamicPlasma::with_prices(2_500, 3_000, zero_target_cfg);
        assert_eq!(dp.next_fusion_price(21_000), 2_500);
        assert_eq!(dp.next_work_price(21_000), 3_000);
    }

    #[test]
    fn next_resource_price_keeps_price_on_zero_denominator() {
        let zero_denom_cfg = PlasmaVariables {
            max_base_plasma_in_momentum: 4_200_000,
            fused_plasma_target: 1_050_000,
            pow_plasma_target: 1_050_000,
            max_price_change_percent: 10,
            price_change_denominator: 0,
        };
        let dp = DynamicPlasma::with_prices(4_000, 1_000, zero_denom_cfg);
        assert_eq!(dp.next_fusion_price(0), 4_000);
        assert_eq!(dp.next_work_price(4_200_000), 1_000);
    }

    /// `SetVariables` accepts these parameters. Two blocks per momentum that pay in fused plasma
    /// and carry a little work then double the work price every time, up to `u64::MAX`.
    #[test]
    fn work_price_can_saturate_with_accepted_parameters() {
        let config = PlasmaVariables {
            pow_plasma_target: 1,
            max_price_change_percent: 100,
            price_change_denominator: 1,
            ..PlasmaVariables::defaults()
        };
        let block = AccountBlock {
            base_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            fused_plasma: ACCOUNT_BLOCK_BASE_PLASMA,
            difficulty: 3_000,
            ..Default::default()
        };
        let (mut fusion_price, mut work_price) = (MIN_RESOURCE_PRICE, MIN_RESOURCE_PRICE);
        let mut momentums = 0;
        while work_price != u64::MAX {
            let dp = DynamicPlasma::with_prices(fusion_price, work_price, config);
            assert!(dp.valid_price(&block), "work price {work_price}");
            let used = dp.compute_total_base_plasma([&block, &block]);
            fusion_price = dp.next_fusion_price(used.fusion);
            let next = dp.next_work_price(used.pow);
            assert!(next > work_price, "work price stays at {work_price}");
            work_price = next;
            momentums += 1;
        }
        assert_eq!(momentums, 55);
    }

    #[test]
    fn compute_base_plasma_is_all_work_on_zero_prices() {
        let mixed_block = AccountBlock {
            base_plasma: 21_000,
            fused_plasma: 10_000,
            difficulty: 31_500_000,
            ..Default::default()
        };
        let dp = DynamicPlasma::with_prices(0, 0, PlasmaVariables::defaults());
        assert_eq!(
            dp.compute_base_plasma(&mixed_block),
            BasePlasma::new(0, 21_000)
        );
    }

    #[test]
    fn compute_base_plasma_is_all_work_on_sub_unit_difficulty_with_zero_work_price() {
        let sub_unit_block = AccountBlock {
            base_plasma: 21_000,
            fused_plasma: 10_000,
            difficulty: POW_DIFFICULTY_PER_PLASMA - 1,
            ..Default::default()
        };
        let dp = DynamicPlasma::with_prices(1_000, 0, PlasmaVariables::defaults());
        assert_eq!(
            dp.compute_base_plasma(&sub_unit_block),
            BasePlasma::new(0, 21_000)
        );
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
        assert_eq!(fused_amount_to_plasma(&I512::from_i64(i64::MIN)), 0);
        assert_eq!(pre_dp::fused_amount_to_plasma(&I512::from_i64(i64::MIN)), 0);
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

        // 129-bit signed numerator boundary where `delta * current_price` overflows `i128` and
        // exercises the `I512` fallback directly (both positive and negative!).
        let extreme_cfg = PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: 1,
            pow_plasma_target: u64::MAX,
            max_price_change_percent: 10,
            price_change_denominator: 20,
        };
        let dp_extreme = DynamicPlasma::with_prices(u64::MAX, u64::MAX, extreme_cfg);
        // Positive 129b overflow clamps to `floor(u64::MAX * 110 / 100)`, which saturates.
        assert_eq!(dp_extreme.next_fusion_price(u64::MAX), u64::MAX);
        // Negative 129b overflow with non-multiple denom (20):
        // floor(-u64::MAX / 20) = -922_337_203_685_477_581 (trunc_div would yield ...580 -> +1!).
        assert_eq!(dp_extreme.next_work_price(0), 17_524_406_870_024_074_034);

        // Negative 129b overflow with non-multiple target (`u64::MAX - 1`) and `denom = 1`:
        // `delta = -(3 * 2^62 - 2)`, `delta * u64::MAX` overflows `i128`,
        // `floor_div(target)` = `-(3 * 2^62 - 1)` -> `2^62` (`trunc_div(target)` would give `2^62 + 1`!).
        let target_nm_cfg = PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: u64::MAX - 1,
            pow_plasma_target: 1,
            max_price_change_percent: 100,
            price_change_denominator: 1,
        };
        let dp_target_nm = DynamicPlasma::with_prices(u64::MAX, u64::MAX, target_nm_cfg);
        assert_eq!(dp_target_nm.next_fusion_price(1u64 << 62), 1u64 << 62);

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

    /// BUG_CATALOG RS-21 & #622 (`f1238d27`): Shrinking property verifying bit-for-bit equality
    /// between `next_resource_price` (`i128` fast path + `I512` fallback), pure `I512::floor_div`,
    /// and Bend `plasma.bend::Dp.next_price` (`div_ceil` downward step + clamp + floor) across
    /// arbitrary `u64` inputs (including `129`-bit overflow boundaries & `pct > 100`).
    #[test]
    fn prop_next_resource_price_floor_div_and_bend_parity() {
        check_prop("prop_next_resource_price_floor_div_and_bend_parity", |g| {
            let gen_u64 = |g: &mut zenon_testkit::Gen| -> u64 {
                match g.range_u64(0..=5) {
                    0 => 0,
                    1 => g.range_u64(1..=10_000),
                    2 => g.range_u64(1_000..=5_000_000),
                    3 => (1u64 << 62) + g.range_u64(0..=1_000),
                    4 => u64::MAX - g.range_u64(0..=1_000),
                    _ => g.u64(),
                }
            };
            let current = gen_u64(g);
            let used = gen_u64(g);
            let target = gen_u64(g).max(1);
            let pct = g.range_u64(0..=255) as u8;
            let denom = g.range_u64(1..=255) as u8;

            let cfg = PlasmaVariables {
                max_base_plasma_in_momentum: 4_200_000,
                fused_plasma_target: target,
                pow_plasma_target: target,
                max_price_change_percent: pct,
                price_change_denominator: denom,
            };
            let dp = DynamicPlasma::with_prices(current, current, cfg);
            let got = dp.next_resource_price(current, used, target);
            let i512_got = if used == target {
                current
            } else {
                dp.next_resource_price_i512(current, used, target)
            };
            prop_assert_eq!(got, i512_got);

            // When `pct <= 100`, cross-check against Bend `plasma.bend::Dp.next_price`
            // (`div_ceil` on downward steps, exact `U256` naturals) across the full `u64` range,
            // including the 129-bit `I512` fallback. Only an upward step can pass `u64::MAX`.
            if pct <= 100 {
                let div_ceil = |x: U256, d: u64| -> U256 {
                    let du = U256::from_u64(d);
                    let (q, r) = x.div_rem(du);
                    if r.is_zero() {
                        q
                    } else {
                        q.checked_add(U256::ONE).expect("fits")
                    }
                };
                let cur_u = U256::from_u64(current);
                let bend = match used.cmp(&target) {
                    Ordering::Equal => current,
                    Ordering::Greater => {
                        let d_u = U256::from_u64(used - target);
                        let (s1, _) = cur_u
                            .checked_mul(d_u)
                            .expect("128b")
                            .div_rem(U256::from_u64(target));
                        let (delta, _) = s1.div_rem(U256::from_u64(u64::from(denom)));
                        let (max_next, _) = cur_u
                            .checked_mul_u64(100 + u64::from(pct))
                            .expect("73b")
                            .div_rem(U256::from_u64(100));
                        cur_u
                            .checked_add(delta)
                            .expect("fits")
                            .min(max_next)
                            .max(U256::from_u64(MIN_RESOURCE_PRICE))
                            .min(U256::from_u64(u64::MAX))
                            .low_u64()
                    }
                    Ordering::Less => {
                        let d_u = U256::from_u64(target - used);
                        let s1 = div_ceil(cur_u.checked_mul(d_u).expect("128b"), target);
                        let delta = div_ceil(s1, u64::from(denom));
                        let (min_next, _) = cur_u
                            .checked_mul_u64(100 - u64::from(pct))
                            .expect("73b")
                            .div_rem(U256::from_u64(100));
                        cur_u
                            .saturating_sub(delta)
                            .max(min_next)
                            .max(U256::from_u64(MIN_RESOURCE_PRICE))
                            .low_u64()
                    }
                };
                prop_assert_eq!(got, bend);
                if used != target {
                    prop_assert!(got >= MIN_RESOURCE_PRICE);
                }
                if current >= MIN_RESOURCE_PRICE {
                    match used.cmp(&target) {
                        Ordering::Greater => prop_assert!(got >= current),
                        Ordering::Less => prop_assert!(got <= current),
                        Ordering::Equal => prop_assert_eq!(got, current),
                    }
                }
            }
            Ok(())
        });
    }

    /// BUG_CATALOG #616 (`e7f53363`), #628, #630, #633: Exact `U256` `valid_price`,
    /// `higher_price` strict weak ordering (antisymmetry/reflexivity/transitivity), and
    /// `compute_base_plasma` conservation (`fusion + pow == base_plasma`).
    #[test]
    fn prop_valid_price_higher_price_and_base_plasma_invariants() {
        check_prop(
            "prop_valid_price_higher_price_and_base_plasma_invariants",
            |g| {
                let gen_price = |g: &mut zenon_testkit::Gen| -> u64 {
                    match g.range_u64(0..=3) {
                        0 => MIN_RESOURCE_PRICE,
                        1 => g.range_u64(1..=100_000),
                        2 => (1u64 << 61) + g.range_u64(0..=1_000),
                        _ => g.range_u64(1..=u64::MAX),
                    }
                };
                let fp = gen_price(g);
                let wp = gen_price(g);
                let dp = DynamicPlasma::with_prices(fp, wp, PlasmaVariables::defaults());

                let gen_blk = |g: &mut zenon_testkit::Gen| -> AccountBlock {
                    AccountBlock {
                        base_plasma: g.range_u64(1..=500_000),
                        fused_plasma: g.range_u64(0..=MAX_FUSION_PLASMA_FOR_ACCOUNT),
                        difficulty: g.range_u64(0..=MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK),
                        ..Default::default()
                    }
                };
                let a = gen_blk(g);
                let b = gen_blk(g);

                // Conservation: `fusion + pow == base_plasma` for any non-embedded block with valid denom.
                let bp = dp.compute_base_plasma(&a);
                prop_assert_eq!(bp.total(), a.base_plasma);

                // Reflexivity & antisymmetry of `higher_price`.
                prop_assert_eq!(dp.higher_price(&a, &a), Err(DpError::BlockPriceSame));
                match (dp.higher_price(&a, &b), dp.higher_price(&b, &a)) {
                    (Ok(()), Err(DpError::BlockPriceWorse))
                    | (Err(DpError::BlockPriceWorse), Ok(()))
                    | (Err(DpError::BlockPriceSame), Err(DpError::BlockPriceSame)) => {}
                    (ab, ba) => {
                        return Err(format!("antisymmetry violated: ab={ab:?}, ba={ba:?}"));
                    }
                }

                // Scale invariance & base-plasma monotonicity of `higher_price`:
                // Doubling `base_plasma` at fixed payment strictly lowers price per unit base plasma;
                // doubling both `fused_plasma` (with `difficulty == 0`) and `base_plasma` preserves exact price.
                if a.fused_plasma > 0 {
                    let base_only_a = AccountBlock {
                        base_plasma: a.base_plasma,
                        fused_plasma: a.fused_plasma,
                        difficulty: 0,
                        ..Default::default()
                    };
                    let doubled_base = AccountBlock {
                        base_plasma: a.base_plasma * 2,
                        fused_plasma: a.fused_plasma,
                        difficulty: 0,
                        ..Default::default()
                    };
                    let doubled_both = AccountBlock {
                        base_plasma: a.base_plasma * 2,
                        fused_plasma: a.fused_plasma * 2,
                        difficulty: 0,
                        ..Default::default()
                    };
                    prop_assert_eq!(dp.higher_price(&base_only_a, &doubled_base), Ok(()));
                    prop_assert_eq!(
                        dp.higher_price(&base_only_a, &doubled_both),
                        Err(DpError::BlockPriceSame)
                    );
                }

                // Monotonicity of `valid_price`: adding fused plasma or difficulty can never turn a
                // valid-price block invalid!
                if dp.valid_price(&a) {
                    let mut boosted = a.clone();
                    boosted.fused_plasma = boosted.fused_plasma.saturating_add(1);
                    prop_assert!(dp.valid_price(&boosted));
                    let mut boosted_pow = a;
                    boosted_pow.difficulty = boosted_pow
                        .difficulty
                        .saturating_add(POW_DIFFICULTY_PER_PLASMA);
                    prop_assert!(dp.valid_price(&boosted_pow));
                }
                Ok(())
            },
        );
    }
}
