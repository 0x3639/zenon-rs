//! Liquidity embedded contract (`vm/embedded/implementation/liquidity.go`).
//!
//! 1:1 port of Go `UpdateEmbeddedLiquidityMethod`, `FundMethod`, `BurnZnnMethod`,
//! `SetTokenTupleMethod` (with `DynamicPlasmaSpork` send-rule override), `LiquidityStakeMethod`,
//! `CancelLiquidityStakeMethod`, `UpdateRewardEmbeddedLiquidityMethod`, `SetIsHalted`,
//! `UnlockLiquidityStakeEntries`, `SetAdditionalReward`, `ChangeAdministratorLiquidity`,
//! `NominateGuardiansLiquidity` (with `DynamicPlasmaSpork` send-rule override),
//! `ProposeAdministratorLiquidity`, and `EmergencyLiquidity`, plus `liquidity_test.go` and
//! `liquidity_budget_guard_test.go`.

use std::collections::{HashMap, HashSet};

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    liquidity_reward_for_epoch, PlasmaTable, VmError, LIQUIDITY_QSR_TOTAL_PERCENTAGES,
    LIQUIDITY_STAKE_WEIGHTS, LIQUIDITY_ZNN_TOTAL_PERCENTAGES,
};
use zenon_abi::definition::{
    self, BurnParam, FundParam, LiquidityStakeEntry, RewardDeposit, SetAdditionalRewardParam,
    TokenTuple, TokenTuplesParam, ABI_COMMON, ABI_LIQUIDITY, ABI_TOKEN, BURN_METHOD_NAME,
    DONATE_METHOD_NAME, MINT_METHOD_NAME, SET_ADDITIONAL_REWARD_METHOD_NAME,
};
use zenon_common::crypto;
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U256, U512, U768};
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{
    Address, Hash, ZenonTokenStandard, ACCELERATOR_CONTRACT, LIQUIDITY_CONTRACT,
    QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_common::{zdebug, zerror};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::implementation::common::{
    add_reward, check_and_perform_update, check_and_perform_update_epoch,
    check_nominated_guardians, check_security_initialized, time_challenge,
};
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

#[inline]
fn i512_to_u256(val: I512, label: &str) -> ExecResult<U256> {
    if val.is_negative() {
        return Err(ExecError::vm_panic(format!("{label}: negative value")));
    }
    val.abs()
        .try_narrow::<4>()
        .ok_or_else(|| ExecError::vm_panic(format!("{label}: exceeds U256")))
}

/// Computes `floor((reward * weight) / denom)` in full 768-bit unsigned arithmetic
/// (`docs/NUMERIC_BOUNDS.md` rows #126–#129), avoiding overflow even for adversarial `> U512`
/// intermediate products (`reward <= 2^289`, `weight <= 2^273` -> `<= 562` bits).
#[inline]
fn mul_div_u768_full(reward: U512, weight: U512, denom: U512) -> ExecResult<U512> {
    if denom.is_zero() {
        return Err(ExecError::vm_panic(
            "liquidity reward division by zero total_cumulated",
        ));
    }
    let prod: U768 = reward
        .widen::<12>()
        .checked_mul(weight.widen::<12>())
        .ok_or_else(|| ExecError::vm_panic("liquidity reward U768 product overflow"))?;
    let (q, _) = prod.div_rem(denom.widen::<12>());
    q.try_narrow::<8>()
        .ok_or_else(|| ExecError::vm_panic("liquidity reward quotient exceeds U512"))
}

/// Original `Update` embedded method for the Liquidity contract prior to
/// `BridgeAndLiquiditySpork` (`implementation.UpdateEmbeddedLiquidityMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdateEmbeddedLiquidityMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdateEmbeddedLiquidityMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, ctx.params()) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid update - syntactic validation failed: contract=liquidity address={} reason={}", send_block.address, err));
            return Err(err);
        }

        if let Err(err) = check_and_perform_update(ctx) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid update - cannot perform update: contract=liquidity address={} reason={}", send_block.address, err));
            return Err(err);
        }

        update_liquidity_rewards(ctx)
    }
}

fn compute_liquidity_rewards_for_epoch(epoch: u64) -> ExecResult<Vec<AccountBlock>> {
    let (total_znn_amount, total_qsr_amount) = liquidity_reward_for_epoch(epoch);
    zdebug!(target: targets::EMBEDDED, &format!("updating liquidity reward: contract=liquidity epoch={} znn_amount={} qsr_amount={}", epoch, total_znn_amount, total_qsr_amount));

    // Exact Go parity (`liquidity.go:84-105`): TokenStandard left zero, Amount = 0.
    Ok(vec![
        AccountBlock {
            to_address: TOKEN_CONTRACT,
            amount: WireInt::ZERO,
            data: ABI_TOKEN
                .pack_method(
                    MINT_METHOD_NAME,
                    &[
                        ZNN_TOKEN_STANDARD.into(),
                        AbiValue::from(total_znn_amount),
                        LIQUIDITY_CONTRACT.into(),
                    ],
                )
                .map_err(ExecError::from_dwe_abi)?,
            ..Default::default()
        },
        AccountBlock {
            to_address: TOKEN_CONTRACT,
            amount: WireInt::ZERO,
            data: ABI_TOKEN
                .pack_method(
                    MINT_METHOD_NAME,
                    &[
                        QSR_TOKEN_STANDARD.into(),
                        AbiValue::from(total_qsr_amount),
                        LIQUIDITY_CONTRACT.into(),
                    ],
                )
                .map_err(ExecError::from_dwe_abi)?,
            ..Default::default()
        },
    ])
}

fn update_liquidity_rewards(ctx: &mut EmbeddedVmCtx<'_>) -> ExecResult<Vec<AccountBlock>> {
    let mut last_epoch =
        definition::get_last_epoch_update(&ctx.storage()).map_err(ExecError::from_dwe_def)?;
    let mut result = Vec::new();
    let max_epochs = ctx.params().max_epochs_per_update;

    loop {
        // Exact Go parity (`liquidity.go:117`): advance epoch BEFORE checking len(result) cap.
        let epoch_res = check_and_perform_update_epoch(ctx, &mut last_epoch);
        let is_too_recent =
            matches!(&epoch_res, Err(e) if e.is_vm_error(VmError::EpochUpdateTooRecent));
        if is_too_recent || result.len() >= max_epochs {
            zdebug!(target: targets::EMBEDDED, &format!("invalid update - rewards not due yet: contract=liquidity epoch={}", last_epoch.last_epoch.saturating_add(1)));
            return Ok(result);
        }
        if let Err(err) = epoch_res {
            zerror!(target: targets::EMBEDDED, &format!("unknown panic: contract=liquidity reason={}", err));
            return Err(err);
        }

        let blocks = compute_liquidity_rewards_for_epoch(last_epoch.last_epoch as u64)?;
        result.extend(blocks);
    }
}

/// `Fund` embedded method (`implementation.FundMethod`).
#[derive(Debug, Clone, Copy)]
pub struct FundMethod {
    pub method_name: &'static str,
}

impl FundMethod {
    /// Returns a zero fee (kept for Go API parity).
    pub fn fee(&self) -> ExecResult<U256> {
        Ok(U256::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> ExecResult<FundParam> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(FundParam {
            znn_reward: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            qsr_reward: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for FundMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if params.spork_address != Some(block.address) {
            return Err(VmError::PermissionDenied.into());
        }
        let param = self.unpack(&block.data)?;
        let packed = ABI_LIQUIDITY
            .pack_method(
                self.method_name,
                &[
                    AbiValue::from(param.znn_reward),
                    AbiValue::from(param.qsr_reward),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let param = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;

        let mut blocks = Vec::new();
        if ctx.is_accelerator_spork_enforced()? {
            let znn_balance = I512::from_uint(ctx.get_balance(ZNN_TOKEN_STANDARD)?.widen::<8>());
            let qsr_balance = I512::from_uint(ctx.get_balance(QSR_TOKEN_STANDARD)?.widen::<8>());

            if znn_balance >= param.znn_reward && qsr_balance >= param.qsr_reward {
                let donate_data = ABI_COMMON
                    .pack_method(DONATE_METHOD_NAME, &[])
                    .map_err(ExecError::from_dwe_abi)?;
                let znn_u256 = i512_to_u256(param.znn_reward, "liquidity fund znn_reward")?;
                let qsr_u256 = i512_to_u256(param.qsr_reward, "liquidity fund qsr_reward")?;
                blocks.push(AccountBlock {
                    address: LIQUIDITY_CONTRACT,
                    to_address: ACCELERATOR_CONTRACT,
                    data: donate_data.clone(),
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: WireInt::from_u256(znn_u256),
                    ..Default::default()
                });
                blocks.push(AccountBlock {
                    address: LIQUIDITY_CONTRACT,
                    to_address: ACCELERATOR_CONTRACT,
                    data: donate_data,
                    token_standard: QSR_TOKEN_STANDARD,
                    amount: WireInt::from_u256(qsr_u256),
                    ..Default::default()
                });
                zdebug!(target: targets::EMBEDDED, &format!("donate reward to accelerator: contract=liquidity znn_amount={} qsr_amount={}", param.znn_reward, param.qsr_reward));
            } else {
                zdebug!(
                    target: targets::EMBEDDED,
                    "invalid send reward - not enough funds: contract=liquidity",
                );
                return Err(VmError::InvalidTokenOrAmount.into());
            }
        }
        Ok(blocks)
    }
}

/// `BurnZnn` embedded method (`implementation.BurnZnnMethod`).
#[derive(Debug, Clone, Copy)]
pub struct BurnZnnMethod {
    pub method_name: &'static str,
}

impl BurnZnnMethod {
    /// Returns a zero fee (kept for Go API parity).
    pub fn fee(&self) -> ExecResult<U256> {
        Ok(U256::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> ExecResult<BurnParam> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(BurnParam {
            burn_amount: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for BurnZnnMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if params.spork_address != Some(block.address) {
            return Err(VmError::PermissionDenied.into());
        }
        let param = self.unpack(&block.data)?;
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[AbiValue::from(param.burn_amount)])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let param = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;

        let mut blocks = Vec::new();
        if ctx.is_accelerator_spork_enforced()? {
            let znn_balance = I512::from_uint(ctx.get_balance(ZNN_TOKEN_STANDARD)?.widen::<8>());
            if znn_balance >= param.burn_amount {
                let burn_u256 = i512_to_u256(param.burn_amount, "liquidity burn_amount")?;
                blocks.push(AccountBlock {
                    address: LIQUIDITY_CONTRACT,
                    to_address: TOKEN_CONTRACT,
                    data: ABI_TOKEN
                        .pack_method(BURN_METHOD_NAME, &[])
                        .map_err(ExecError::from_dwe_abi)?,
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: WireInt::from_u256(burn_u256),
                    ..Default::default()
                });
                zdebug!(target: targets::EMBEDDED, &format!("burn ZNN: contract=liquidity znn_amount={}", param.burn_amount));
            } else {
                zdebug!(
                    target: targets::EMBEDDED,
                    "invalid burn ZNN - not enough funds: contract=liquidity",
                );
                return Err(VmError::InvalidTokenOrAmount.into());
            }
        }
        Ok(blocks)
    }
}

/// Stricter `SetTokenTuple` percentage validation gated on `DynamicPlasmaSpork` (issue #198;
/// `implementation.CheckTokenTuplePercentages`).
///
/// Rejects any per-token percentage above its basis-point denominator and sums in `u64` so
/// oversized `u32` values cannot wrap to `10_000`.
pub fn check_token_tuple_percentages(param: &TokenTuplesParam) -> ExecResult<()> {
    if param.znn_percentages.is_empty() {
        return Ok(());
    }
    let mut total_znn: u64 = 0;
    for &p in &param.znn_percentages {
        if p > LIQUIDITY_ZNN_TOTAL_PERCENTAGES {
            return Err(VmError::InvalidPercentages.into());
        }
        total_znn += u64::from(p);
    }
    let mut total_qsr: u64 = 0;
    for &p in &param.qsr_percentages {
        if p > LIQUIDITY_QSR_TOTAL_PERCENTAGES {
            return Err(VmError::InvalidPercentages.into());
        }
        total_qsr += u64::from(p);
    }
    if total_znn != u64::from(LIQUIDITY_ZNN_TOTAL_PERCENTAGES)
        || total_qsr != u64::from(LIQUIDITY_QSR_TOTAL_PERCENTAGES)
    {
        return Err(VmError::InvalidPercentages.into());
    }
    Ok(())
}

/// `SetTokenTuple` embedded method (`implementation.SetTokenTupleMethod`).
#[derive(Debug, Clone, Copy)]
pub struct SetTokenTupleMethod {
    pub method_name: &'static str,
}

impl SetTokenTupleMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<TokenTuplesParam> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(TokenTuplesParam {
            token_standards: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_vec_go_string()
                .map_err(|_| VmError::UnpackError)?,
            znn_percentages: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_vec_u32()
                .map_err(|_| VmError::UnpackError)?,
            qsr_percentages: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_vec_u32()
                .map_err(|_| VmError::UnpackError)?,
            min_amounts: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_vec_big_int()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for SetTokenTupleMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let length = param.token_standards.len();
        if length != param.znn_percentages.len()
            || length != param.qsr_percentages.len()
            || length != param.min_amounts.len()
        {
            return Err(VmError::ForbiddenParam.into());
        }

        if length != 0 {
            // Exact Go pre-spork parity: wrapping u32 accumulation. Post-DynamicPlasmaSpork
            // overflow is rejected by `validate_send_block_dynamic_plasma` and `receive_block`.
            let mut total_znn: u32 = 0;
            let mut total_qsr: u32 = 0;
            let mut tokens_map: HashSet<String> = HashSet::with_capacity(length);

            for index in 0..length {
                let zts = ZenonTokenStandard::parse(&param.token_standards[index])
                    .map_err(|err| ExecError::revert_msg(err.to_string()))?;
                if zts == ZenonTokenStandard::ZERO {
                    return Err(VmError::ForbiddenParam.into());
                }
                if !tokens_map.insert(zts.to_string()) {
                    return Err(VmError::ForbiddenParam.into());
                }
                total_znn = total_znn.wrapping_add(param.znn_percentages[index]);
                total_qsr = total_qsr.wrapping_add(param.qsr_percentages[index]);
            }

            if total_znn != LIQUIDITY_ZNN_TOTAL_PERCENTAGES
                || total_qsr != LIQUIDITY_QSR_TOTAL_PERCENTAGES
            {
                return Err(VmError::InvalidPercentages.into());
            }
        }

        let packed = ABI_LIQUIDITY
            .pack_method(
                self.method_name,
                &[
                    param.token_standards.as_slice().into(),
                    param.znn_percentages.as_slice().into(),
                    param.qsr_percentages.as_slice().into(),
                    param.min_amounts.as_slice().into(),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<()> {
        let param = self.unpack(&block.data)?;
        check_token_tuple_percentages(&param)
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let param = self.unpack(&send_block.data)?;

        if ctx.is_dynamic_plasma_spork_enforced()? {
            check_token_tuple_percentages(&param)?;
        }

        check_security_initialized(ctx)?;

        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        liquidity_info.token_tuples = (0..param.token_standards.len())
            .map(|i| TokenTuple {
                token_standard: param.token_standards[i].clone(),
                znn_percentage: param.znn_percentages[i],
                qsr_percentage: param.qsr_percentages[i],
                min_amount: param.min_amounts[i],
            })
            .collect();
        let liquidity_info_variable =
            definition::encode_liquidity_info(&liquidity_info).map_err(ExecError::from_dwe_def)?;

        let security_info =
            definition::get_security_info_variable_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;

        let tuple_slices: Vec<&[u8]> = liquidity_info_variable
            .token_tuples
            .iter()
            .map(Vec::as_slice)
            .collect();
        let params_hash = crypto::hash(&tuple_slices);

        let tc = time_challenge(
            ctx,
            self.method_name,
            &params_hash,
            security_info.soft_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        liquidity_info_variable
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

/// `LiquidityStake` embedded method (`implementation.LiquidityStakeMethod`).
#[derive(Debug, Clone, Copy)]
pub struct LiquidityStakeMethod {
    pub method_name: &'static str,
}

/// Computes `LIQUIDITY_STAKE_WEIGHTS[period] * amount` in full `U512` (up to 259 bits),
/// preserving Go's `abi.U256(n)` mod-`2^256` masking exclusively inside `abi::pack`
/// (`docs/NUMERIC_BOUNDS.md` §1).
fn get_weighted_liquidity_stake_amount(
    amount: U256,
    staking_time: i64,
    stake_time_unit_sec: i64,
) -> ExecResult<I512> {
    let period = (staking_time / stake_time_unit_sec) as usize;
    let factor = U512::from_u64(LIQUIDITY_STAKE_WEIGHTS[period] as u64);
    let weighted = factor
        .checked_mul(amount.widen::<8>())
        .ok_or_else(|| ExecError::vm_panic("weighted liquidity stake amount overflow"))?;
    Ok(I512::from_uint(weighted))
}

impl LiquidityStakeMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<i64> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let stake_time = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_i64()
            .map_err(|_| VmError::UnpackError)?;
        Ok(stake_time)
    }
}

impl EmbeddedMethod for LiquidityStakeMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let stake_time = self.unpack(&block.data)?;
        if stake_time < params.stake_time_min_sec
            || stake_time > params.stake_time_max_sec
            || params.stake_time_unit_sec <= 0
            || stake_time % params.stake_time_unit_sec != 0
        {
            return Err(VmError::InvalidStakingPeriod.into());
        }

        let period = (stake_time / params.stake_time_unit_sec) as usize;
        if period >= LIQUIDITY_STAKE_WEIGHTS.len() {
            return Err(VmError::InvalidStakingPeriod.into());
        }

        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[stake_time.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let stake_time = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;

        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let momentum_unix = system_time_to_unix_secs(momentum.timestamp_time());

        let liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_dwe_def)?;

        let sent_amount_u256 = send_block
            .amount
            .as_u256()
            .ok_or_else(|| ExecError::vm_panic("liquidity stake amount exceeds U256"))?;
        let sent_amount_i512 = I512::from_uint(sent_amount_u256.widen::<8>());

        let sent_zts_str = send_block.token_standard.to_string();
        let mut found = false;
        for token_tuple in &liquidity_info.token_tuples {
            if token_tuple.token_standard == sent_zts_str {
                if sent_amount_i512 < token_tuple.min_amount {
                    return Err(VmError::InvalidTokenOrAmount.into());
                }
                found = true;
                break;
            }
        }
        if !found {
            return Err(VmError::InvalidToken.into());
        }

        let stake_entry = LiquidityStakeEntry {
            amount: sent_amount_i512,
            token_standard: send_block.token_standard,
            weighted_amount: get_weighted_liquidity_stake_amount(
                sent_amount_u256,
                stake_time,
                ctx.params().stake_time_unit_sec,
            )?,
            start_time: momentum_unix,
            revoke_time: 0,
            expiration_time: momentum_unix.saturating_add(stake_time),
            stake_address: send_block.address,
            id: send_block.hash,
        };

        stake_entry
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("created liquidity stake entry: contract=stake id={} owner={} amount={} weighted_amount={} duration_in_days={}", stake_entry.id, stake_entry.stake_address, stake_entry.amount, stake_entry.weighted_amount, stake_time / 24 / 60 / 60));
        Ok(Vec::new())
    }
}

/// `CancelLiquidityStake` embedded method (`implementation.CancelLiquidityStakeMethod`).
#[derive(Debug, Clone, Copy)]
pub struct CancelLiquidityStakeMethod {
    pub method_name: &'static str,
}

impl CancelLiquidityStakeMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<Hash> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let id = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_hash()
            .map_err(|_| VmError::UnpackError)?;
        Ok(id)
    }
}

impl EmbeddedMethod for CancelLiquidityStakeMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let id = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[id.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let id = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;

        let mut stake_info =
            definition::get_liquidity_stake_entry(&ctx.storage(), id, send_block.address)
                .map_err(ExecError::from_revert_def)?;

        if stake_info.revoke_time != 0 && ctx.is_dynamic_plasma_spork_enforced()? {
            return Err(VmError::StakeAlreadyRevoked.into());
        }

        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let momentum_unix = system_time_to_unix_secs(momentum.timestamp_time());

        if stake_info.expiration_time > momentum_unix {
            return Err(VmError::RevokeNotDue.into());
        }

        let amount_u256 = i512_to_u256(stake_info.amount, "cancel liquidity stake amount")?;
        stake_info.revoke_time = momentum_unix;
        stake_info.amount = I512::ZERO;
        stake_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        zdebug!(target: targets::EMBEDDED, &format!("revoked liquidity stake entry: contract=stake id={} owner={} start_time={} revoke_time={}", stake_info.id, stake_info.stake_address, stake_info.start_time, stake_info.revoke_time));

        Ok(vec![AccountBlock {
            address: LIQUIDITY_CONTRACT,
            to_address: stake_info.stake_address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_u256(amount_u256),
            token_standard: stake_info.token_standard,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

/// Post-`BridgeAndLiquiditySpork` `Update` embedded method
/// (`implementation.UpdateRewardEmbeddedLiquidityMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdateRewardEmbeddedLiquidityMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdateRewardEmbeddedLiquidityMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, ctx.params()) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid update - syntactic validation failed: contract=liquidity address={} reason={}", send_block.address, err));
            return Err(err);
        }

        if let Err(err) = check_and_perform_update(ctx) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid update - cannot perform update: contract=liquidity address={} reason={}", send_block.address, err));
            return Err(err);
        }

        update_liquidity_stake_rewards(ctx)
    }
}

fn get_weighted_liquidity_stake(
    info: &LiquidityStakeEntry,
    mut start_time: i64,
    mut end_time: i64,
) -> ExecResult<U512> {
    start_time = start_time.max(info.start_time);
    if info.revoke_time != 0 {
        end_time = end_time.min(info.revoke_time);
    }
    if start_time >= end_time {
        return Ok(U512::ZERO);
    }
    let dur = (i128::from(end_time) - i128::from(start_time)) as u128;
    if info.weighted_amount.is_negative() {
        return Err(ExecError::vm_panic(
            "liquidity stake weighted_amount is negative",
        ));
    }
    U512::from_u128(dur)
        .checked_mul(info.weighted_amount.abs())
        .ok_or_else(|| ExecError::vm_panic("liquidity stake weight overflow"))
}

pub(crate) fn compute_liquidity_stake_rewards_for_epoch(
    ctx: &mut EmbeddedVmCtx<'_>,
    epoch: u64,
) -> ExecResult<Vec<AccountBlock>> {
    let liquidity_info = definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
        .map_err(ExecError::from_revert_def)?;
    let (base_znn, base_qsr) = liquidity_reward_for_epoch(epoch);
    let mut total_znn_amount: U512 = base_znn.widen::<8>();
    let mut total_qsr_amount: U512 = base_qsr.widen::<8>();

    if liquidity_info.is_halted {
        return Ok(vec![
            AccountBlock {
                to_address: TOKEN_CONTRACT,
                amount: WireInt::ZERO,
                data: ABI_TOKEN
                    .pack_method(
                        MINT_METHOD_NAME,
                        &[
                            ZNN_TOKEN_STANDARD.into(),
                            AbiValue::from(base_znn),
                            LIQUIDITY_CONTRACT.into(),
                        ],
                    )
                    .map_err(ExecError::from_dwe_abi)?,
                ..Default::default()
            },
            AccountBlock {
                to_address: TOKEN_CONTRACT,
                amount: WireInt::ZERO,
                data: ABI_TOKEN
                    .pack_method(
                        MINT_METHOD_NAME,
                        &[
                            QSR_TOKEN_STANDARD.into(),
                            AbiValue::from(base_qsr),
                            LIQUIDITY_CONTRACT.into(),
                        ],
                    )
                    .map_err(ExecError::from_dwe_abi)?,
                ..Default::default()
            },
        ]);
    }

    let znn_balance = I512::from_uint(ctx.get_balance(ZNN_TOKEN_STANDARD)?.widen::<8>());
    let qsr_balance = I512::from_uint(ctx.get_balance(QSR_TOKEN_STANDARD)?.widen::<8>());
    let mut blocks = Vec::new();

    if znn_balance >= liquidity_info.znn_reward && qsr_balance >= liquidity_info.qsr_reward {
        if liquidity_info.znn_reward.is_positive() {
            let add_znn_u256 = i512_to_u256(liquidity_info.znn_reward, "liquidity znn_reward")?;
            total_znn_amount = total_znn_amount
                .checked_add(add_znn_u256.widen::<8>())
                .ok_or_else(|| ExecError::vm_panic("liquidity total_znn_amount overflow"))?;
            blocks.push(AccountBlock {
                address: LIQUIDITY_CONTRACT,
                to_address: TOKEN_CONTRACT,
                data: ABI_TOKEN
                    .pack_method(BURN_METHOD_NAME, &[])
                    .map_err(ExecError::from_dwe_abi)?,
                token_standard: ZNN_TOKEN_STANDARD,
                amount: WireInt::from_u256(add_znn_u256),
                ..Default::default()
            });
            zdebug!(target: targets::EMBEDDED, &format!("distribute znn rewards from the liquidity contract: contract=liquidity znn_amount={}", liquidity_info.znn_reward));
        }
        if liquidity_info.qsr_reward.is_positive() {
            let add_qsr_u256 = i512_to_u256(liquidity_info.qsr_reward, "liquidity qsr_reward")?;
            total_qsr_amount = total_qsr_amount
                .checked_add(add_qsr_u256.widen::<8>())
                .ok_or_else(|| ExecError::vm_panic("liquidity total_qsr_amount overflow"))?;
            blocks.push(AccountBlock {
                address: LIQUIDITY_CONTRACT,
                to_address: TOKEN_CONTRACT,
                data: ABI_TOKEN
                    .pack_method(BURN_METHOD_NAME, &[])
                    .map_err(ExecError::from_dwe_abi)?,
                token_standard: QSR_TOKEN_STANDARD,
                amount: WireInt::from_u256(add_qsr_u256),
                ..Default::default()
            });
            zdebug!(target: targets::EMBEDDED, &format!("distribute qsr rewards from the liquidity contract: contract=liquidity qsr_amount={}", liquidity_info.qsr_reward));
        }
    }

    let (start_time, end_time) = ctx.epoch_ticker().to_time(epoch);
    let start_unix = system_time_to_unix_secs(start_time);
    let end_unix = system_time_to_unix_secs(end_time);

    let mut total_znn_funds = U512::ZERO;
    let mut total_qsr_funds = U512::ZERO;

    zdebug!(target: targets::EMBEDDED, &format!("updating liquidity stake reward: contract=liquidity epoch={} znn_total_amount={} qsr_total_amount={}", epoch, total_znn_amount, total_qsr_amount));

    let mut znn_rewards: HashMap<String, U512> =
        HashMap::with_capacity(liquidity_info.token_tuples.len());
    let mut qsr_rewards: HashMap<String, U512> =
        HashMap::with_capacity(liquidity_info.token_tuples.len());

    for token in &liquidity_info.token_tuples {
        let key = token.token_standard.to_string_lossy().into_owned();
        let (znn_reward, _) = total_znn_amount
            .checked_mul(U512::from_u64(u64::from(token.znn_percentage)))
            .ok_or_else(|| ExecError::vm_panic("liquidity znn tuple percentage product overflow"))?
            .div_rem_u64(u64::from(LIQUIDITY_ZNN_TOTAL_PERCENTAGES));
        let (qsr_reward, _) = total_qsr_amount
            .checked_mul(U512::from_u64(u64::from(token.qsr_percentage)))
            .ok_or_else(|| ExecError::vm_panic("liquidity qsr tuple percentage product overflow"))?
            .div_rem_u64(u64::from(LIQUIDITY_QSR_TOTAL_PERCENTAGES));
        zdebug!(target: targets::EMBEDDED, &format!("calculating percentages for each token: contract=liquidity epoch={} token_standard={} znn_percentage={} qsr_percentage={} znn_rewards={} qsr_rewards={}", epoch, key, token.znn_percentage, token.qsr_percentage, znn_reward, qsr_reward));
        znn_rewards.insert(key.clone(), znn_reward);
        qsr_rewards.insert(key, qsr_reward);
    }

    let liquidity_stake_list = definition::get_all_liquidity_stake_entries(&ctx.storage())
        .map_err(ExecError::from_dwe_def)?;

    let mut cumulated_stake: HashMap<String, U512> = HashMap::new();
    for stake_entry in &liquidity_stake_list {
        let weighted = get_weighted_liquidity_stake(stake_entry, start_unix, end_unix)?;
        let key = stake_entry.token_standard.to_string();
        let acc = cumulated_stake.entry(key).or_insert(U512::ZERO);
        *acc = acc
            .checked_add(weighted)
            .ok_or_else(|| ExecError::vm_panic("liquidity cumulated_stake overflow"))?;
    }

    let dp_enforced = ctx.is_dynamic_plasma_spork_enforced()?;
    for stake_entry in &liquidity_stake_list {
        let token_key = stake_entry.token_standard.to_string();
        let znn_reward = znn_rewards.get(&token_key).copied();
        let qsr_reward = qsr_rewards.get(&token_key).copied();
        let total_cumulated = cumulated_stake.get(&token_key).copied();

        let (Some(znn_reward), Some(qsr_reward), Some(total_cumulated)) =
            (znn_reward, qsr_reward, total_cumulated)
        else {
            if stake_entry.revoke_time != 0 && stake_entry.revoke_time < end_unix && dp_enforced {
                stake_entry
                    .delete(&mut ctx.storage_mut())
                    .map_err(ExecError::from_dwe_def)?;
            }
            continue;
        };
        if total_cumulated.is_zero() {
            if stake_entry.revoke_time != 0 && stake_entry.revoke_time < end_unix && dp_enforced {
                stake_entry
                    .delete(&mut ctx.storage_mut())
                    .map_err(ExecError::from_dwe_def)?;
            }
            continue;
        }

        let weight = get_weighted_liquidity_stake(stake_entry, start_unix, end_unix)?;
        let znn_amount = mul_div_u768_full(znn_reward, weight, total_cumulated)?;
        let qsr_amount = mul_div_u768_full(qsr_reward, weight, total_cumulated)?;

        add_reward(
            ctx,
            epoch,
            &RewardDeposit {
                address: stake_entry.stake_address,
                znn: I512::from_uint(znn_amount),
                qsr: I512::from_uint(qsr_amount),
            },
        )?;

        total_znn_funds = total_znn_funds
            .checked_add(znn_amount)
            .ok_or_else(|| ExecError::vm_panic("liquidity total_znn_funds overflow"))?;
        total_qsr_funds = total_qsr_funds
            .checked_add(qsr_amount)
            .ok_or_else(|| ExecError::vm_panic("liquidity total_qsr_funds overflow"))?;

        zdebug!(target: targets::EMBEDDED, &format!("updating liquidity stake reward: contract=liquidity id={} stake_address={} token_standard={} znn_amount={} qsr_amount={}", stake_entry.id, stake_entry.stake_address, stake_entry.token_standard, znn_amount, qsr_amount));

        if stake_entry.revoke_time != 0 && stake_entry.revoke_time < end_unix {
            stake_entry
                .delete(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }
    }

    if total_znn_funds > total_znn_amount || total_qsr_funds > total_qsr_amount {
        return Err(VmError::InvalidRewards.into());
    }

    if total_znn_funds < total_znn_amount {
        let znn_reward = total_znn_amount
            .checked_sub(total_znn_funds)
            .ok_or_else(|| ExecError::vm_panic("liquidity znn remainder underflow"))?;
        blocks.push(AccountBlock {
            to_address: TOKEN_CONTRACT,
            amount: WireInt::ZERO,
            data: ABI_TOKEN
                .pack_method(
                    MINT_METHOD_NAME,
                    &[
                        ZNN_TOKEN_STANDARD.into(),
                        AbiValue::from(I512::from_uint(znn_reward)),
                        LIQUIDITY_CONTRACT.into(),
                    ],
                )
                .map_err(ExecError::from_dwe_abi)?,
            ..Default::default()
        });
        zdebug!(target: targets::EMBEDDED, &format!("updating liquidity balance: contract=liquidity epoch={} znn_reward={}", epoch, znn_reward));
    }

    if total_qsr_funds < total_qsr_amount {
        let qsr_reward = total_qsr_amount
            .checked_sub(total_qsr_funds)
            .ok_or_else(|| ExecError::vm_panic("liquidity qsr remainder underflow"))?;
        blocks.push(AccountBlock {
            to_address: TOKEN_CONTRACT,
            amount: WireInt::ZERO,
            data: ABI_TOKEN
                .pack_method(
                    MINT_METHOD_NAME,
                    &[
                        QSR_TOKEN_STANDARD.into(),
                        AbiValue::from(I512::from_uint(qsr_reward)),
                        LIQUIDITY_CONTRACT.into(),
                    ],
                )
                .map_err(ExecError::from_dwe_abi)?,
            ..Default::default()
        });
        zdebug!(target: targets::EMBEDDED, &format!("updating liquidity balance: contract=liquidity epoch={} qsr_reward={}", epoch, qsr_reward));
    }

    Ok(blocks)
}

fn update_liquidity_stake_rewards(ctx: &mut EmbeddedVmCtx<'_>) -> ExecResult<Vec<AccountBlock>> {
    let mut last_epoch =
        definition::get_last_epoch_update(&ctx.storage()).map_err(ExecError::from_dwe_def)?;

    match check_and_perform_update_epoch(ctx, &mut last_epoch) {
        Err(e) if e.is_vm_error(VmError::EpochUpdateTooRecent) => {
            zdebug!(target: targets::EMBEDDED, &format!("invalid update - rewards not due yet: contract=liquidity epoch={}", last_epoch.last_epoch.saturating_add(1)));
            return Ok(Vec::new());
        }
        Err(err) => {
            zerror!(target: targets::EMBEDDED, &format!("unknown panic: contract=liquidity reason={}", err));
            return Err(err);
        }
        Ok(()) => {}
    }

    compute_liquidity_stake_rewards_for_epoch(ctx, last_epoch.last_epoch as u64)
}

/// `SetIsHalted` embedded method (`implementation.SetIsHalted`).
#[derive(Debug, Clone, Copy)]
pub struct SetIsHalted {
    pub method_name: &'static str,
}

impl SetIsHalted {
    fn unpack(&self, data: &[u8]) -> ExecResult<bool> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let halted = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_bool()
            .map_err(|_| VmError::UnpackError)?;
        Ok(halted)
    }
}

impl EmbeddedMethod for SetIsHalted {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let halted = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[halted.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let halted = self.unpack(&send_block.data)?;

        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        liquidity_info.is_halted = halted;
        let liquidity_info_variable =
            definition::encode_liquidity_info(&liquidity_info).map_err(ExecError::from_dwe_def)?;
        liquidity_info_variable
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

/// `UnlockLiquidityStakeEntries` embedded method (`implementation.UnlockLiquidityStakeEntries`).
#[derive(Debug, Clone, Copy)]
pub struct UnlockLiquidityStakeEntries {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UnlockLiquidityStakeEntries {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let liquidity_stake_list = definition::get_all_liquidity_stake_entries(&ctx.storage())
            .map_err(ExecError::from_dwe_def)?;
        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let momentum_unix = system_time_to_unix_secs(momentum.timestamp_time());

        for mut entry in liquidity_stake_list {
            if entry.token_standard == send_block.token_standard
                && entry.expiration_time > momentum_unix
            {
                entry.expiration_time = momentum_unix;
                entry
                    .save(&mut ctx.storage_mut())
                    .map_err(ExecError::from_dwe_def)?;
            }
        }
        Ok(Vec::new())
    }
}

/// `SetAdditionalReward` embedded method (`implementation.SetAdditionalReward`).
#[derive(Debug, Clone, Copy)]
pub struct SetAdditionalReward {
    pub method_name: &'static str,
}

impl SetAdditionalReward {
    fn unpack(&self, data: &[u8]) -> ExecResult<SetAdditionalRewardParam> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(SetAdditionalRewardParam {
            znn_reward: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            qsr_reward: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for SetAdditionalReward {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(
                self.method_name,
                &[
                    AbiValue::from(param.znn_reward),
                    AbiValue::from(param.qsr_reward),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let param = self.unpack(&send_block.data)?;

        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        // Exact Go parity (`liquidity.go:1111-1121`): ABI-pack (uint256, uint256) without selector.
        let packed_with_selector = ABI_LIQUIDITY
            .pack_method(
                SET_ADDITIONAL_REWARD_METHOD_NAME,
                &[
                    AbiValue::from(param.znn_reward),
                    AbiValue::from(param.qsr_reward),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        let params_hash = crypto::hash_bytes(&packed_with_selector[4..]);

        let security_info =
            definition::get_security_info_variable_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        let tc = time_challenge(
            ctx,
            self.method_name,
            &params_hash,
            security_info.soft_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        liquidity_info.znn_reward = param.znn_reward;
        liquidity_info.qsr_reward = param.qsr_reward;
        let liquidity_info_variable =
            definition::encode_liquidity_info(&liquidity_info).map_err(ExecError::from_dwe_def)?;
        liquidity_info_variable
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

/// `ChangeAdministrator` embedded method for Liquidity
/// (`implementation.ChangeAdministratorLiquidity`).
#[derive(Debug, Clone, Copy)]
pub struct ChangeAdministratorLiquidity {
    pub method_name: &'static str,
}

impl ChangeAdministratorLiquidity {
    fn unpack(&self, data: &[u8]) -> ExecResult<Address> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let addr = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_address()
            .map_err(|_| VmError::UnpackError)?;
        Ok(addr)
    }
}

impl EmbeddedMethod for ChangeAdministratorLiquidity {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let address = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let parsed = Address::parse(&address.to_string()).map_err(|_| VmError::ForbiddenParam)?;
        if parsed.is_zero() {
            return Err(VmError::ForbiddenParam.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[address.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let address = self.unpack(&send_block.data)?;

        check_security_initialized(ctx)?;

        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let security_info =
            definition::get_security_info_variable_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        let params_hash = crypto::hash_bytes(address.bytes());
        let tc = time_challenge(
            ctx,
            self.method_name,
            &params_hash,
            security_info.administrator_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        liquidity_info.administrator = address;
        let liquidity_info_variable =
            definition::encode_liquidity_info(&liquidity_info).map_err(ExecError::from_dwe_def)?;
        liquidity_info_variable
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

/// `NominateGuardians` embedded method for Liquidity
/// (`implementation.NominateGuardiansLiquidity`).
#[derive(Debug, Clone, Copy)]
pub struct NominateGuardiansLiquidity {
    pub method_name: &'static str,
}

impl NominateGuardiansLiquidity {
    fn unpack(&self, data: &[u8]) -> ExecResult<Vec<Address>> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let guardians = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_vec_address()
            .map_err(|_| VmError::UnpackError)?;
        Ok(guardians)
    }
}

impl EmbeddedMethod for NominateGuardiansLiquidity {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let guardians = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if guardians.len() < params.min_guardians {
            return Err(VmError::InvalidGuardians.into());
        }
        for &address in &guardians {
            let parsed =
                Address::parse(&address.to_string()).map_err(|_| VmError::ForbiddenParam)?;
            if parsed.is_zero() {
                return Err(VmError::ForbiddenParam.into());
            }
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[guardians.as_slice().into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<()> {
        let guardians = self.unpack(&block.data)?;
        check_nominated_guardians(&guardians, params)
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let mut guardians = self.unpack(&send_block.data)?;

        if ctx.is_dynamic_plasma_spork_enforced()? {
            check_nominated_guardians(&guardians, ctx.params())?;
        }

        let liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let mut security_info =
            definition::get_security_info_variable_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;

        guardians.sort_by_key(ToString::to_string);

        let mut guardians_bytes = Vec::with_capacity(guardians.len() * 20);
        for g in &guardians {
            guardians_bytes.extend_from_slice(g.bytes());
        }
        let params_hash = crypto::hash_bytes(&guardians_bytes);
        let tc = time_challenge(
            ctx,
            self.method_name,
            &params_hash,
            security_info.administrator_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        security_info.guardians_votes = vec![Address::ZERO; guardians.len()];
        security_info.guardians = guardians;
        security_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

/// `ProposeAdministrator` embedded method for Liquidity
/// (`implementation.ProposeAdministratorLiquidity`).
#[derive(Debug, Clone, Copy)]
pub struct ProposeAdministratorLiquidity {
    pub method_name: &'static str,
}

impl ProposeAdministratorLiquidity {
    fn unpack(&self, data: &[u8]) -> ExecResult<Address> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let addr = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_address()
            .map_err(|_| VmError::UnpackError)?;
        Ok(addr)
    }
}

impl EmbeddedMethod for ProposeAdministratorLiquidity {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let address = self.unpack(&block.data)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let parsed = Address::parse(&address.to_string()).map_err(|_| VmError::ForbiddenParam)?;
        if parsed.is_zero() {
            return Err(VmError::ForbiddenParam.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[address.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        let proposed_address = self.unpack(&send_block.data)?;

        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        if !liquidity_info.administrator.is_zero() {
            return Err(VmError::NotEmergency.into());
        }

        let mut security_info =
            definition::get_security_info_variable_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;

        let mut found = false;
        for (idx, guardian) in security_info.guardians.iter().enumerate() {
            if *guardian == send_block.address {
                found = true;
                if let Some(slot) = security_info.guardians_votes.get_mut(idx) {
                    *slot = proposed_address;
                }
                break;
            }
        }
        if !found {
            return Err(VmError::NotGuardian.into());
        }

        let elected = tally_guardian_majority(
            &security_info.guardians_votes,
            security_info.guardians.len(),
            ctx.is_dynamic_plasma_spork_enforced()?,
        )?;

        if let Some(voted_address) = elected {
            liquidity_info.administrator = voted_address;
            let liquidity_info_variable = definition::encode_liquidity_info(&liquidity_info)
                .map_err(ExecError::from_dwe_def)?;
            liquidity_info_variable
                .save(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
            security_info.guardians_votes.fill(Address::ZERO);
        }

        security_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

/// Shared guardian-majority tally used by both Liquidity and Bridge `ProposeAdministrator`.
///
/// Post-`DynamicPlasmaSpork`: uses full-width `usize` counters and threshold (`guardians_len / 2`).
/// Pre-`DynamicPlasmaSpork`: preserves Go's legacy `uint8` truncation & wrapping counter
/// (`liquidity.go:1485-1512`, `bridge.go:2369-2396`).
pub(crate) fn tally_guardian_majority(
    guardian_votes: &[Address],
    guardians_len: usize,
    dp_enforced: bool,
) -> ExecResult<Option<Address>> {
    if dp_enforced {
        let mut votes: HashMap<Address, usize> = HashMap::new();
        let threshold = guardians_len / 2;
        for &vote in guardian_votes {
            if !vote.is_zero() {
                let count = votes.entry(vote).or_insert(0);
                *count += 1;
                if *count > threshold {
                    let parsed =
                        Address::parse(&vote.to_string()).map_err(|_| VmError::ForbiddenParam)?;
                    if parsed.is_zero() {
                        return Err(VmError::ForbiddenParam.into());
                    }
                    return Ok(Some(parsed));
                }
            }
        }
    } else {
        let mut votes: HashMap<Address, u8> = HashMap::new();
        let threshold = (guardians_len / 2) as u8;
        for &vote in guardian_votes {
            if !vote.is_zero() {
                let count = votes.entry(vote).or_insert(0);
                *count = count.wrapping_add(1);
                if *count > threshold {
                    let parsed =
                        Address::parse(&vote.to_string()).map_err(|_| VmError::ForbiddenParam)?;
                    if parsed.is_zero() {
                        return Err(VmError::ForbiddenParam.into());
                    }
                    return Ok(Some(parsed));
                }
            }
        }
    }
    Ok(None)
}

/// `Emergency` embedded method for Liquidity (`implementation.EmergencyLiquidity`).
#[derive(Debug, Clone, Copy)]
pub struct EmergencyLiquidity {
    pub method_name: &'static str,
}

impl EmbeddedMethod for EmergencyLiquidity {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_LIQUIDITY
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &send_block.data)
            .map_err(|_| VmError::UnpackError)?;

        check_security_initialized(ctx)?;

        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&ctx.storage(), ctx.params())
                .map_err(ExecError::from_revert_def)?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        liquidity_info.administrator = Address::ZERO;
        liquidity_info.is_halted = true;

        let liquidity_info_variable =
            definition::encode_liquidity_info(&liquidity_info).map_err(ExecError::from_dwe_def)?;
        liquidity_info_variable
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use zenon_abi::definition::{LiquidityInfo, MintParam, SET_TOKEN_TUPLE_METHOD_NAME};
    use zenon_abi::GoString;
    use zenon_common::types::Hash;

    use super::*;
    use crate::embedded::implementation::group_a::test_support::make_test_env;

    fn new_test_liquidity_context() -> EmbeddedVmCtx<'static> {
        let params =
            Arc::new(ProtocolParams::alphanet().with_epoch_duration(Duration::from_secs(1)));
        let (ctx, _, _) = make_test_env(LIQUIDITY_CONTRACT, 10, 1_000_000_000, 0, true, params);
        ctx
    }

    /// 1:1 port of Go `liquidity_test.go::TestSetTokenTuple_ReceiveBlockRejectsWrappingPercentages`.
    #[test]
    fn test_set_token_tuple_receive_block_rejects_wrapping_percentages() {
        let mut ctx = new_test_liquidity_context();
        let admin = Address::parse_panic("z1qqaswvt0e3cc5sm7lygkyza9ra63cr8e6zre09");
        let zts1 = ZenonTokenStandard::from_bytes_panic(b"tok1aaaaaa");
        let zts2 = ZenonTokenStandard::from_bytes_panic(b"tok2bbbbbb");

        let wrap_znn: Vec<u32> = vec![4_294_957_296, 20_000];
        let valid_qsr: Vec<u32> = vec![5_000, 5_000];
        let min_amounts = vec![I512::from_u64(1000), I512::from_u64(2000)];

        let send_block = AccountBlock {
            address: admin,
            to_address: LIQUIDITY_CONTRACT,
            data: TokenTuplesParam {
                token_standards: vec![
                    GoString::from(zts1.to_string()),
                    GoString::from(zts2.to_string()),
                ],
                znn_percentages: wrap_znn,
                qsr_percentages: valid_qsr,
                min_amounts,
            }
            .pack()
            .unwrap(),
            amount: WireInt::ZERO,
            ..Default::default()
        };

        let method = SetTokenTupleMethod {
            method_name: SET_TOKEN_TUPLE_METHOD_NAME,
        };
        // Legacy ValidateSendBlock passes (wrapping u32 == 10_000), while DP check & ReceiveBlock reject.
        assert!(method
            .validate_send_block(&send_block, ctx.params())
            .is_ok());
        assert!(method
            .validate_send_block_dynamic_plasma(&send_block, ctx.params())
            .unwrap_err()
            .is_vm_error(VmError::InvalidPercentages));
        assert!(method
            .receive_block(&mut ctx, &send_block)
            .unwrap_err()
            .is_vm_error(VmError::InvalidPercentages));
    }

    /// 1:1 port of Go `liquidity_test.go::TestSetTokenTuple_ReceiveBlockRejectsQSRWrappingPercentages`.
    #[test]
    fn test_set_token_tuple_receive_block_rejects_qsr_wrapping_percentages() {
        let mut ctx = new_test_liquidity_context();
        let admin = Address::parse_panic("z1qqaswvt0e3cc5sm7lygkyza9ra63cr8e6zre09");
        let zts1 = ZenonTokenStandard::from_bytes_panic(b"tok1aaaaaa");
        let zts2 = ZenonTokenStandard::from_bytes_panic(b"tok2bbbbbb");

        let valid_znn: Vec<u32> = vec![5_000, 5_000];
        let wrap_qsr: Vec<u32> = vec![4_294_957_296, 20_000];
        let min_amounts = vec![I512::from_u64(1000), I512::from_u64(2000)];

        let send_block = AccountBlock {
            address: admin,
            to_address: LIQUIDITY_CONTRACT,
            data: TokenTuplesParam {
                token_standards: vec![
                    GoString::from(zts1.to_string()),
                    GoString::from(zts2.to_string()),
                ],
                znn_percentages: valid_znn,
                qsr_percentages: wrap_qsr,
                min_amounts,
            }
            .pack()
            .unwrap(),
            amount: WireInt::ZERO,
            ..Default::default()
        };

        let method = SetTokenTupleMethod {
            method_name: SET_TOKEN_TUPLE_METHOD_NAME,
        };
        assert!(method
            .receive_block(&mut ctx, &send_block)
            .unwrap_err()
            .is_vm_error(VmError::InvalidPercentages));
    }

    #[test]
    fn test_set_token_tuple_rejects_invalid_zts_as_revert_msg() {
        let mut ctx = new_test_liquidity_context();
        let admin = Address::parse_panic("z1qqaswvt0e3cc5sm7lygkyza9ra63cr8e6zre09");
        let send_block = AccountBlock {
            address: admin,
            to_address: LIQUIDITY_CONTRACT,
            data: TokenTuplesParam {
                token_standards: vec![GoString::from("not-a-valid-zts")],
                znn_percentages: vec![10_000],
                qsr_percentages: vec![10_000],
                min_amounts: vec![I512::from_u64(1)],
            }
            .pack()
            .unwrap(),
            amount: WireInt::ZERO,
            ..Default::default()
        };

        let method = SetTokenTupleMethod {
            method_name: SET_TOKEN_TUPLE_METHOD_NAME,
        };
        let send_err = method
            .validate_send_block(&send_block, ctx.params())
            .unwrap_err();
        assert!(
            matches!(send_err, ExecError::RevertMsg(_)),
            "expected RevertMsg, got {send_err:?}"
        );
        assert!(send_err.is_revert());
        assert!(!send_err.is_vm_run_panic());

        let recv_err = method.receive_block(&mut ctx, &send_block).unwrap_err();
        assert!(
            matches!(recv_err, ExecError::RevertMsg(_)),
            "expected RevertMsg, got {recv_err:?}"
        );
        assert!(recv_err.is_revert());
        assert!(!recv_err.is_vm_run_panic());
    }

    /// The texts are what `types.ParseZTS` of go-zenon-v1 prints for these bytes.
    #[test]
    fn set_token_tuple_reports_what_is_wrong_with_the_token_string() {
        let params = new_test_liquidity_context().params().clone();
        let method = SetTokenTupleMethod {
            method_name: SET_TOKEN_TUPLE_METHOD_NAME,
        };
        for (token, text) in [
            (&b"\xff"[..], "crypto: invalid bech32 string length"),
            (
                b"zts1\xff\xff\xff\xff\xff",
                "crypto: invalid bech32 character",
            ),
            (
                b"Zts1\xff\xff\xff\xff\xff",
                "crypto: invalid bech32 character",
            ),
            (b"zts1qqqqqqqqqq", "crypto: invalid bech32 checksum"),
        ] {
            let send_block = AccountBlock {
                to_address: LIQUIDITY_CONTRACT,
                data: TokenTuplesParam {
                    token_standards: vec![GoString::from(token.to_vec())],
                    znn_percentages: vec![10_000],
                    qsr_percentages: vec![10_000],
                    min_amounts: vec![I512::from_u64(1)],
                }
                .pack()
                .unwrap(),
                ..Default::default()
            };
            let err = method
                .validate_send_block(&send_block, &params)
                .unwrap_err();
            assert_eq!(err.to_string(), text, "{token:?}");
            assert!(err.is_revert());
        }
    }

    fn seed_liquidity_reward_run(
        ctx: &mut EmbeddedVmCtx<'_>,
        znn: [u32; 2],
        qsr: [u32; 2],
    ) -> Address {
        let first = ZenonTokenStandard::new(&[b"liq-1"]);
        let second = ZenonTokenStandard::new(&[b"liq-2"]);
        let info = LiquidityInfo {
            administrator: Address::ZERO,
            is_halted: false,
            znn_reward: I512::ZERO,
            qsr_reward: I512::ZERO,
            token_tuples: vec![
                TokenTuple {
                    token_standard: GoString::from(first.to_string()),
                    znn_percentage: znn[0],
                    qsr_percentage: qsr[0],
                    min_amount: I512::from_u64(1),
                },
                TokenTuple {
                    token_standard: GoString::from(second.to_string()),
                    znn_percentage: znn[1],
                    qsr_percentage: qsr[1],
                    min_amount: I512::from_u64(1),
                },
            ],
        };
        let variable = definition::encode_liquidity_info(&info).unwrap();
        variable.save(&mut ctx.storage_mut()).unwrap();

        let staker = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
        LiquidityStakeEntry {
            amount: I512::from_u64(10),
            token_standard: first,
            weighted_amount: I512::from_u64(10),
            start_time: 0,
            revoke_time: 0,
            expiration_time: 100,
            stake_address: staker,
            id: Hash::from_hex("0000000000000000000000000000000000000000000000000000000000000001")
                .unwrap(),
        }
        .save(&mut ctx.storage_mut())
        .unwrap();
        staker
    }

    /// 1:1 port of Go `liquidity_budget_guard_test.go::TestComputeLiquidityStakeRewards_OverflowingTupleTripsBudgetGuard`.
    #[test]
    fn test_compute_liquidity_stake_rewards_overflowing_tuple_trips_budget_guard() {
        for (name, znn, qsr) in [
            (
                "znn-overflow",
                [4_294_957_296u32, 20_000],
                [5_000u32, 5_000],
            ),
            (
                "qsr-overflow",
                [5_000u32, 5_000],
                [4_294_957_296u32, 20_000],
            ),
        ] {
            let mut ctx = new_test_liquidity_context();
            seed_liquidity_reward_run(&mut ctx, znn, qsr);
            let err = compute_liquidity_stake_rewards_for_epoch(&mut ctx, 0).unwrap_err();
            assert!(
                err.is_vm_error(VmError::InvalidRewards),
                "{name}: expected InvalidRewards, got {err}"
            );
        }
    }

    /// 1:1 port of Go `liquidity_budget_guard_test.go::TestComputeLiquidityStakeRewards_ValidTuplesPayOut`.
    #[test]
    fn test_compute_liquidity_stake_rewards_valid_tuples_pay_out() {
        let mut ctx = new_test_liquidity_context();
        let staker = seed_liquidity_reward_run(&mut ctx, [5_000, 5_000], [5_000, 5_000]);
        let blocks = compute_liquidity_stake_rewards_for_epoch(&mut ctx, 0).unwrap();
        let (znn, qsr) = liquidity_reward_for_epoch(0);
        let half_znn = I512::from_uint(znn.div_rem_u64(2).0.widen::<8>());
        let half_qsr = I512::from_uint(qsr.div_rem_u64(2).0.widen::<8>());

        assert_eq!(blocks.len(), 2);
        for (i, (want_zts, want_amt)) in [
            (ZNN_TOKEN_STANDARD, half_znn),
            (QSR_TOKEN_STANDARD, half_qsr),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(blocks[i].to_address, TOKEN_CONTRACT);
            assert!(blocks[i].amount.is_zero());
            let param = MintParam::unpack(&blocks[i].data).unwrap();
            assert_eq!(param.token_standard, want_zts);
            assert_eq!(param.amount, want_amt);
            assert_eq!(param.receive_address, LIQUIDITY_CONTRACT);
        }

        let deposit = definition::get_reward_deposit(&ctx.storage(), &staker).unwrap();
        assert_eq!(deposit.znn, half_znn);
        assert_eq!(deposit.qsr, half_qsr);
    }
}
