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

use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_traits::Zero;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    liquidity_reward_for_epoch, PlasmaTable, VmError, LIQUIDITY_QSR_TOTAL_PERCENTAGES,
    LIQUIDITY_STAKE_WEIGHTS, LIQUIDITY_ZNN_TOTAL_PERCENTAGES,
};
use zenon_abi::definition::{
    self, BurnParam, DefinitionError, FundParam, LiquidityStakeEntry, RewardDeposit,
    SetAdditionalRewardParam, TokenTuple, TokenTuplesParam, ABI_COMMON, ABI_LIQUIDITY, ABI_TOKEN,
    BURN_METHOD_NAME, DONATE_METHOD_NAME, MINT_METHOD_NAME, SET_ADDITIONAL_REWARD_METHOD_NAME,
};
use zenon_common::crypto;
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{
    Address, ZenonTokenStandard, ACCELERATOR_CONTRACT, LIQUIDITY_CONTRACT, QSR_TOKEN_STANDARD,
    TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::implementation::common::{
    add_reward, check_and_perform_update, check_and_perform_update_epoch,
    check_nominated_guardians, check_security_initialized, time_challenge,
};
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

/// Original `Update` embedded method for the Liquidity contract prior to
/// `BridgeAndLiquiditySpork` (`implementation.UpdateEmbeddedLiquidityMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdateEmbeddedLiquidityMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdateEmbeddedLiquidityMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, context.params()) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                address = %send_block.address,
                reason = %err,
                "invalid update - syntactic validation failed"
            );
            return Err(err);
        }

        if let Err(err) = check_and_perform_update(context) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                address = %send_block.address,
                reason = %err,
                "invalid update - cannot perform update"
            );
            return Err(err);
        }

        update_liquidity_rewards(context)
    }
}

fn compute_liquidity_rewards_for_epoch(epoch: u64) -> Vec<AccountBlock> {
    let (total_znn_amount, total_qsr_amount) = liquidity_reward_for_epoch(epoch);
    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "liquidity",
        epoch,
        znn_amount = %total_znn_amount,
        qsr_amount = %total_qsr_amount,
        "updating liquidity reward"
    );

    // Exact Go parity (`liquidity.go:84-105`): TokenStandard left zero, Amount = 0.
    vec![
        AccountBlock {
            to_address: TOKEN_CONTRACT,
            amount: BigInt::ZERO,
            data: ABI_TOKEN.pack_method_panic(
                MINT_METHOD_NAME,
                &[
                    ZNN_TOKEN_STANDARD.into(),
                    AbiValue::from(&total_znn_amount),
                    LIQUIDITY_CONTRACT.into(),
                ],
            ),
            ..Default::default()
        },
        AccountBlock {
            to_address: TOKEN_CONTRACT,
            amount: BigInt::ZERO,
            data: ABI_TOKEN.pack_method_panic(
                MINT_METHOD_NAME,
                &[
                    QSR_TOKEN_STANDARD.into(),
                    AbiValue::from(&total_qsr_amount),
                    LIQUIDITY_CONTRACT.into(),
                ],
            ),
            ..Default::default()
        },
    ]
}

fn update_liquidity_rewards(context: &dyn AccountVmContext) -> VmResult<Vec<AccountBlock>> {
    let mut last_epoch = definition::get_last_epoch_update(&*context.storage())?;
    let mut result = Vec::new();
    let max_epochs = context.params().max_epochs_per_update;

    loop {
        // Exact Go parity (`liquidity.go:117`): advance epoch BEFORE checking len(result) cap.
        let epoch_res = check_and_perform_update_epoch(context, &mut last_epoch);
        let is_too_recent =
            matches!(&epoch_res, Err(e) if e.is_vm_error(VmError::EpochUpdateTooRecent));
        if is_too_recent || result.len() >= max_epochs {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                epoch = last_epoch.last_epoch.saturating_add(1),
                "invalid update - rewards not due yet"
            );
            return Ok(result);
        }
        if let Err(err) = epoch_res {
            tracing::error!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                reason = %err,
                "unknown panic"
            );
            return Err(err);
        }

        let blocks = compute_liquidity_rewards_for_epoch(last_epoch.last_epoch as u64);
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
    pub fn fee(&self) -> VmResult<BigInt> {
        Ok(BigInt::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> VmResult<FundParam> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(FundParam {
            znn_reward: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
            qsr_reward: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for FundMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
        if params.spork_address != Some(block.address) {
            return Err(VmError::PermissionDenied.into());
        }
        let param = self.unpack(&block.data)?;
        block.data = ABI_LIQUIDITY.pack_method(
            self.method_name,
            &[
                AbiValue::from(&param.znn_reward),
                AbiValue::from(&param.qsr_reward),
            ],
        )?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = deal_with_err(self.unpack(&send_block.data));

        let mut blocks = Vec::new();
        if context.is_accelerator_spork_enforced() {
            let znn_balance = context.get_balance(ZNN_TOKEN_STANDARD)?;
            let qsr_balance = context.get_balance(QSR_TOKEN_STANDARD)?;

            if znn_balance >= param.znn_reward && qsr_balance >= param.qsr_reward {
                let donate_data = ABI_COMMON.pack_method_panic(DONATE_METHOD_NAME, &[]);
                blocks.push(AccountBlock {
                    address: LIQUIDITY_CONTRACT,
                    to_address: ACCELERATOR_CONTRACT,
                    data: donate_data.clone(),
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: param.znn_reward.clone(),
                    ..Default::default()
                });
                blocks.push(AccountBlock {
                    address: LIQUIDITY_CONTRACT,
                    to_address: ACCELERATOR_CONTRACT,
                    data: donate_data,
                    token_standard: QSR_TOKEN_STANDARD,
                    amount: param.qsr_reward.clone(),
                    ..Default::default()
                });
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "liquidity",
                    znn_amount = %param.znn_reward,
                    qsr_amount = %param.qsr_reward,
                    "donate reward to accelerator"
                );
            } else {
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "liquidity",
                    "invalid send reward - not enough funds"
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
    pub fn fee(&self) -> VmResult<BigInt> {
        Ok(BigInt::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> VmResult<BurnParam> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(BurnParam {
            burn_amount: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for BurnZnnMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
        if params.spork_address != Some(block.address) {
            return Err(VmError::PermissionDenied.into());
        }
        let param = self.unpack(&block.data)?;
        block.data =
            ABI_LIQUIDITY.pack_method(self.method_name, &[AbiValue::from(&param.burn_amount)])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = deal_with_err(self.unpack(&send_block.data));

        let mut blocks = Vec::new();
        if context.is_accelerator_spork_enforced() {
            let znn_balance = context.get_balance(ZNN_TOKEN_STANDARD)?;
            if znn_balance >= param.burn_amount {
                blocks.push(AccountBlock {
                    address: LIQUIDITY_CONTRACT,
                    to_address: TOKEN_CONTRACT,
                    data: ABI_TOKEN.pack_method_panic(BURN_METHOD_NAME, &[]),
                    token_standard: ZNN_TOKEN_STANDARD,
                    amount: param.burn_amount.clone(),
                    ..Default::default()
                });
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "liquidity",
                    znn_amount = %param.burn_amount,
                    "burn ZNN"
                );
            } else {
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "liquidity",
                    "invalid burn ZNN - not enough funds"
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
pub fn check_token_tuple_percentages(param: &TokenTuplesParam) -> VmResult<()> {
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
    fn unpack(&self, data: &[u8]) -> VmResult<TokenTuplesParam> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        if block.amount.sign() != Sign::NoSign {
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
                let zts_str = param.token_standards[index]
                    .as_str()
                    .map_err(|_| VmExecError::Other("invalid zts utf-8".into()))?;
                let zts = ZenonTokenStandard::parse(zts_str)?;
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

        block.data = ABI_LIQUIDITY.pack_method(
            self.method_name,
            &[
                param.token_standards.as_slice().into(),
                param.znn_percentages.as_slice().into(),
                param.qsr_percentages.as_slice().into(),
                param.min_amounts.as_slice().into(),
            ],
        )?;
        Ok(())
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        check_token_tuple_percentages(&param)
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        if context.is_dynamic_plasma_spork_enforced() {
            check_token_tuple_percentages(&param)?;
        }

        check_security_initialized(context)?;

        let storage = context.storage();
        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&*storage, context.params())?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        liquidity_info.token_tuples = (0..param.token_standards.len())
            .map(|i| TokenTuple {
                token_standard: param.token_standards[i].clone(),
                znn_percentage: param.znn_percentages[i],
                qsr_percentage: param.qsr_percentages[i],
                min_amount: param.min_amounts[i].clone(),
            })
            .collect();
        let liquidity_info_variable = definition::encode_liquidity_info(&liquidity_info)?;

        let security_info =
            definition::get_security_info_variable_with_params(&*storage, context.params())?;

        let tuple_slices: Vec<&[u8]> = liquidity_info_variable
            .token_tuples
            .iter()
            .map(Vec::as_slice)
            .collect();
        let params_hash = crypto::hash(&tuple_slices);

        let tc = time_challenge(
            context,
            self.method_name,
            &params_hash,
            security_info.soft_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        deal_with_err(liquidity_info_variable.save(&*storage));
        Ok(Vec::new())
    }
}

/// `LiquidityStake` embedded method (`implementation.LiquidityStakeMethod`).
#[derive(Debug, Clone, Copy)]
pub struct LiquidityStakeMethod {
    pub method_name: &'static str,
}

fn get_weighted_liquidity_stake_amount(
    amount: &BigInt,
    staking_time: i64,
    stake_time_unit_sec: i64,
) -> BigInt {
    let period = (staking_time / stake_time_unit_sec) as usize;
    BigInt::from(LIQUIDITY_STAKE_WEIGHTS[period]) * amount
}

impl LiquidityStakeMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<i64> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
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

        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[stake_time.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let stake_time = deal_with_err(self.unpack(&send_block.data));

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let momentum_unix = system_time_to_unix_secs(momentum.timestamp_time());

        let storage = context.storage();
        let liquidity_info = deal_with_err(definition::get_liquidity_info_with_params(
            &*storage,
            context.params(),
        ));

        let sent_zts_str = send_block.token_standard.to_string();
        let mut found = false;
        for token_tuple in &liquidity_info.token_tuples {
            if token_tuple.token_standard == sent_zts_str {
                if send_block.amount < token_tuple.min_amount {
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
            amount: send_block.amount.clone(),
            token_standard: send_block.token_standard,
            weighted_amount: get_weighted_liquidity_stake_amount(
                &send_block.amount,
                stake_time,
                context.params().stake_time_unit_sec,
            ),
            start_time: momentum_unix,
            revoke_time: 0,
            expiration_time: momentum_unix.saturating_add(stake_time),
            stake_address: send_block.address,
            id: send_block.hash,
        };

        deal_with_err(stake_entry.save(&*storage));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "stake",
            id = %stake_entry.id,
            owner = %stake_entry.stake_address,
            amount = %stake_entry.amount,
            weighted_amount = %stake_entry.weighted_amount,
            duration_in_days = stake_time / 24 / 60 / 60,
            "created liquidity stake entry"
        );
        Ok(Vec::new())
    }
}

/// `CancelLiquidityStake` embedded method (`implementation.CancelLiquidityStakeMethod`).
#[derive(Debug, Clone, Copy)]
pub struct CancelLiquidityStakeMethod {
    pub method_name: &'static str,
}

impl CancelLiquidityStakeMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<zenon_common::types::Hash> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let id = self.unpack(&block.data)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[id.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let id = deal_with_err(self.unpack(&send_block.data));

        let storage = context.storage();
        let mut stake_info =
            match definition::get_liquidity_stake_entry(&*storage, id, send_block.address) {
                Ok(entry) => entry,
                Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                    return Err(VmError::DataNonExistent.into());
                }
                Err(err) => deal_with_err(Err::<LiquidityStakeEntry, _>(err)),
            };

        if stake_info.revoke_time != 0 && context.is_dynamic_plasma_spork_enforced() {
            return Err(VmError::StakeAlreadyRevoked.into());
        }

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let momentum_unix = system_time_to_unix_secs(momentum.timestamp_time());

        if stake_info.expiration_time > momentum_unix {
            return Err(VmError::RevokeNotDue.into());
        }

        let amount = stake_info.amount.clone();
        stake_info.revoke_time = momentum_unix;
        stake_info.amount = BigInt::ZERO;
        deal_with_err(stake_info.save(&*storage));

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "stake",
            id = %stake_info.id,
            owner = %stake_info.stake_address,
            start_time = stake_info.start_time,
            revoke_time = stake_info.revoke_time,
            "revoked liquidity stake entry"
        );

        Ok(vec![AccountBlock {
            address: LIQUIDITY_CONTRACT,
            to_address: stake_info.stake_address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount,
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        if let Err(err) = self.validate_send_block(send_block, context.params()) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                address = %send_block.address,
                reason = %err,
                "invalid update - syntactic validation failed"
            );
            return Err(err);
        }

        if let Err(err) = check_and_perform_update(context) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                address = %send_block.address,
                reason = %err,
                "invalid update - cannot perform update"
            );
            return Err(err);
        }

        update_liquidity_stake_rewards(context)
    }
}

fn get_weighted_liquidity_stake(
    info: &LiquidityStakeEntry,
    mut start_time: i64,
    mut end_time: i64,
) -> BigInt {
    start_time = start_time.max(info.start_time);
    if info.revoke_time != 0 {
        end_time = end_time.min(info.revoke_time);
    }
    if start_time >= end_time {
        return BigInt::ZERO;
    }
    BigInt::from(i128::from(end_time) - i128::from(start_time)) * &info.weighted_amount
}

pub(crate) fn compute_liquidity_stake_rewards_for_epoch(
    context: &dyn AccountVmContext,
    epoch: u64,
) -> VmResult<Vec<AccountBlock>> {
    let storage = context.storage();
    let liquidity_info = definition::get_liquidity_info_with_params(&*storage, context.params())?;
    let (mut total_znn_amount, mut total_qsr_amount) = liquidity_reward_for_epoch(epoch);

    if liquidity_info.is_halted {
        return Ok(vec![
            AccountBlock {
                to_address: TOKEN_CONTRACT,
                amount: BigInt::ZERO,
                data: ABI_TOKEN.pack_method_panic(
                    MINT_METHOD_NAME,
                    &[
                        ZNN_TOKEN_STANDARD.into(),
                        AbiValue::from(&total_znn_amount),
                        LIQUIDITY_CONTRACT.into(),
                    ],
                ),
                ..Default::default()
            },
            AccountBlock {
                to_address: TOKEN_CONTRACT,
                amount: BigInt::ZERO,
                data: ABI_TOKEN.pack_method_panic(
                    MINT_METHOD_NAME,
                    &[
                        QSR_TOKEN_STANDARD.into(),
                        AbiValue::from(&total_qsr_amount),
                        LIQUIDITY_CONTRACT.into(),
                    ],
                ),
                ..Default::default()
            },
        ]);
    }

    let znn_balance = context.get_balance(ZNN_TOKEN_STANDARD)?;
    let qsr_balance = context.get_balance(QSR_TOKEN_STANDARD)?;
    let mut blocks = Vec::new();

    if znn_balance >= liquidity_info.znn_reward && qsr_balance >= liquidity_info.qsr_reward {
        if liquidity_info.znn_reward.sign() == Sign::Plus {
            total_znn_amount += &liquidity_info.znn_reward;
            blocks.push(AccountBlock {
                address: LIQUIDITY_CONTRACT,
                to_address: TOKEN_CONTRACT,
                data: ABI_TOKEN.pack_method_panic(BURN_METHOD_NAME, &[]),
                token_standard: ZNN_TOKEN_STANDARD,
                amount: liquidity_info.znn_reward.clone(),
                ..Default::default()
            });
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                znn_amount = %liquidity_info.znn_reward,
                "distribute znn rewards from the liquidity contract"
            );
        }
        if liquidity_info.qsr_reward.sign() == Sign::Plus {
            total_qsr_amount += &liquidity_info.qsr_reward;
            blocks.push(AccountBlock {
                address: LIQUIDITY_CONTRACT,
                to_address: TOKEN_CONTRACT,
                data: ABI_TOKEN.pack_method_panic(BURN_METHOD_NAME, &[]),
                token_standard: QSR_TOKEN_STANDARD,
                amount: liquidity_info.qsr_reward.clone(),
                ..Default::default()
            });
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                qsr_amount = %liquidity_info.qsr_reward,
                "distribute qsr rewards from the liquidity contract"
            );
        }
    }

    let (start_time, end_time) = context.epoch_ticker().to_time(epoch);
    let start_unix = system_time_to_unix_secs(start_time);
    let end_unix = system_time_to_unix_secs(end_time);

    let mut total_znn_funds = BigInt::ZERO;
    let mut total_qsr_funds = BigInt::ZERO;

    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "liquidity",
        epoch,
        znn_total_amount = %total_znn_amount,
        qsr_total_amount = %total_qsr_amount,
        "updating liquidity stake reward"
    );

    let znn_denom = BigInt::from(LIQUIDITY_ZNN_TOTAL_PERCENTAGES);
    let qsr_denom = BigInt::from(LIQUIDITY_QSR_TOTAL_PERCENTAGES);
    let mut znn_rewards: HashMap<String, BigInt> =
        HashMap::with_capacity(liquidity_info.token_tuples.len());
    let mut qsr_rewards: HashMap<String, BigInt> =
        HashMap::with_capacity(liquidity_info.token_tuples.len());

    for token in &liquidity_info.token_tuples {
        let key = token.token_standard.to_string_lossy().into_owned();
        let znn_reward =
            (&total_znn_amount * BigInt::from(token.znn_percentage)).div_floor(&znn_denom);
        let qsr_reward =
            (&total_qsr_amount * BigInt::from(token.qsr_percentage)).div_floor(&qsr_denom);
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "liquidity",
            epoch,
            token_standard = %key,
            znn_percentage = token.znn_percentage,
            qsr_percentage = token.qsr_percentage,
            znn_rewards = %znn_reward,
            qsr_rewards = %qsr_reward,
            "calculating percentages for each token"
        );
        znn_rewards.insert(key.clone(), znn_reward);
        qsr_rewards.insert(key, qsr_reward);
    }

    let liquidity_stake_list = definition::get_all_liquidity_stake_entries(&*storage);

    let mut cumulated_stake: HashMap<String, BigInt> = HashMap::new();
    for stake_entry in &liquidity_stake_list {
        let weighted = get_weighted_liquidity_stake(stake_entry, start_unix, end_unix);
        let key = stake_entry.token_standard.to_string();
        *cumulated_stake.entry(key).or_insert_with(BigInt::zero) += weighted;
    }

    let dp_enforced = context.is_dynamic_plasma_spork_enforced();
    for stake_entry in &liquidity_stake_list {
        let token_key = stake_entry.token_standard.to_string();
        let znn_reward = znn_rewards.get(&token_key);
        let qsr_reward = qsr_rewards.get(&token_key);
        let total_cumulated = cumulated_stake.get(&token_key);

        let (Some(znn_reward), Some(qsr_reward), Some(total_cumulated)) =
            (znn_reward, qsr_reward, total_cumulated)
        else {
            if stake_entry.revoke_time != 0 && stake_entry.revoke_time < end_unix && dp_enforced {
                deal_with_err(stake_entry.delete(&*storage));
            }
            continue;
        };
        if total_cumulated.is_zero() {
            if stake_entry.revoke_time != 0 && stake_entry.revoke_time < end_unix && dp_enforced {
                deal_with_err(stake_entry.delete(&*storage));
            }
            continue;
        }

        let weight = get_weighted_liquidity_stake(stake_entry, start_unix, end_unix);
        let znn_amount = (znn_reward * &weight) / total_cumulated;
        let qsr_amount = (qsr_reward * &weight) / total_cumulated;

        add_reward(
            context,
            epoch,
            &RewardDeposit {
                address: stake_entry.stake_address,
                znn: znn_amount.clone(),
                qsr: qsr_amount.clone(),
            },
        );

        total_znn_funds += &znn_amount;
        total_qsr_funds += &qsr_amount;

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "liquidity",
            id = %stake_entry.id,
            stake_address = %stake_entry.stake_address,
            token_standard = %stake_entry.token_standard,
            znn_amount = %znn_amount,
            qsr_amount = %qsr_amount,
            "updating liquidity stake reward"
        );

        if stake_entry.revoke_time != 0 && stake_entry.revoke_time < end_unix {
            deal_with_err(stake_entry.delete(&*storage));
        }
    }

    if total_znn_funds > total_znn_amount || total_qsr_funds > total_qsr_amount {
        return Err(VmError::InvalidRewards.into());
    }

    if total_znn_funds < total_znn_amount {
        let znn_reward = &total_znn_amount - &total_znn_funds;
        blocks.push(AccountBlock {
            to_address: TOKEN_CONTRACT,
            amount: BigInt::ZERO,
            data: ABI_TOKEN.pack_method_panic(
                MINT_METHOD_NAME,
                &[
                    ZNN_TOKEN_STANDARD.into(),
                    AbiValue::from(&znn_reward),
                    LIQUIDITY_CONTRACT.into(),
                ],
            ),
            ..Default::default()
        });
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "liquidity",
            epoch,
            znn_reward = %znn_reward,
            "updating liquidity balance"
        );
    }

    if total_qsr_funds < total_qsr_amount {
        let qsr_reward = &total_qsr_amount - &total_qsr_funds;
        blocks.push(AccountBlock {
            to_address: TOKEN_CONTRACT,
            amount: BigInt::ZERO,
            data: ABI_TOKEN.pack_method_panic(
                MINT_METHOD_NAME,
                &[
                    QSR_TOKEN_STANDARD.into(),
                    AbiValue::from(&qsr_reward),
                    LIQUIDITY_CONTRACT.into(),
                ],
            ),
            ..Default::default()
        });
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "liquidity",
            epoch,
            qsr_reward = %qsr_reward,
            "updating liquidity balance"
        );
    }

    Ok(blocks)
}

fn update_liquidity_stake_rewards(context: &dyn AccountVmContext) -> VmResult<Vec<AccountBlock>> {
    let mut last_epoch = definition::get_last_epoch_update(&*context.storage())?;

    match check_and_perform_update_epoch(context, &mut last_epoch) {
        Err(e) if e.is_vm_error(VmError::EpochUpdateTooRecent) => {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                epoch = last_epoch.last_epoch.saturating_add(1),
                "invalid update - rewards not due yet"
            );
            return Ok(Vec::new());
        }
        Err(err) => {
            tracing::error!(
                target: targets::EMBEDDED,
                contract = "liquidity",
                reason = %err,
                "unknown panic"
            );
            return Err(err);
        }
        Ok(()) => {}
    }

    compute_liquidity_stake_rewards_for_epoch(context, last_epoch.last_epoch as u64)
}

/// `SetIsHalted` embedded method (`implementation.SetIsHalted`).
#[derive(Debug, Clone, Copy)]
pub struct SetIsHalted {
    pub method_name: &'static str,
}

impl SetIsHalted {
    fn unpack(&self, data: &[u8]) -> VmResult<bool> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let halted = self.unpack(&block.data)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[halted.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let halted = self.unpack(&send_block.data)?;

        let storage = context.storage();
        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&*storage, context.params())?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        liquidity_info.is_halted = halted;
        let liquidity_info_variable = definition::encode_liquidity_info(&liquidity_info)?;
        deal_with_err(liquidity_info_variable.save(&*storage));
        Ok(Vec::new())
    }
}

/// `UnlockLiquidityStakeEntries` embedded method (`implementation.UnlockLiquidityStakeEntries`).
#[derive(Debug, Clone, Copy)]
pub struct UnlockLiquidityStakeEntries {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UnlockLiquidityStakeEntries {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let storage = context.storage();
        let liquidity_info =
            definition::get_liquidity_info_with_params(&*storage, context.params())?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let liquidity_stake_list = definition::get_all_liquidity_stake_entries(&*storage);
        let momentum = context
            .get_frontier_momentum()?
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let momentum_unix = system_time_to_unix_secs(momentum.timestamp_time());

        for mut entry in liquidity_stake_list {
            if entry.token_standard == send_block.token_standard
                && entry.expiration_time > momentum_unix
            {
                entry.expiration_time = momentum_unix;
                deal_with_err(entry.save(&*storage));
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
    fn unpack(&self, data: &[u8]) -> VmResult<SetAdditionalRewardParam> {
        let mut vals = ABI_LIQUIDITY
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(SetAdditionalRewardParam {
            znn_reward: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
            qsr_reward: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for SetAdditionalReward {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(
            self.method_name,
            &[
                AbiValue::from(&param.znn_reward),
                AbiValue::from(&param.qsr_reward),
            ],
        )?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let param = self.unpack(&send_block.data)?;

        let storage = context.storage();
        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&*storage, context.params())?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        // Exact Go parity (`liquidity.go:1111-1121`): ABI-pack (uint256, uint256) without selector.
        let packed_with_selector = ABI_LIQUIDITY.pack_method(
            SET_ADDITIONAL_REWARD_METHOD_NAME,
            &[
                AbiValue::from(&param.znn_reward),
                AbiValue::from(&param.qsr_reward),
            ],
        )?;
        let params_hash = crypto::hash_bytes(&packed_with_selector[4..]);

        let security_info =
            definition::get_security_info_variable_with_params(&*storage, context.params())?;
        let tc = time_challenge(
            context,
            self.method_name,
            &params_hash,
            security_info.soft_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        liquidity_info.znn_reward = param.znn_reward;
        liquidity_info.qsr_reward = param.qsr_reward;
        let liquidity_info_variable = definition::encode_liquidity_info(&liquidity_info)?;
        deal_with_err(liquidity_info_variable.save(&*storage));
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
    fn unpack(&self, data: &[u8]) -> VmResult<Address> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let address = self.unpack(&block.data)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let parsed = Address::parse(&address.to_string())?;
        if parsed.is_zero() {
            return Err(VmError::ForbiddenParam.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[address.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let address = self.unpack(&send_block.data)?;

        check_security_initialized(context)?;

        let storage = context.storage();
        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&*storage, context.params())?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let security_info =
            definition::get_security_info_variable_with_params(&*storage, context.params())?;
        let params_hash = crypto::hash_bytes(address.bytes());
        let tc = time_challenge(
            context,
            self.method_name,
            &params_hash,
            security_info.administrator_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        liquidity_info.administrator = address;
        let liquidity_info_variable = definition::encode_liquidity_info(&liquidity_info)?;
        deal_with_err(liquidity_info_variable.save(&*storage));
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
    fn unpack(&self, data: &[u8]) -> VmResult<Vec<Address>> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
        let guardians = self.unpack(&block.data)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if guardians.len() < params.min_guardians {
            return Err(VmError::InvalidGuardians.into());
        }
        for &address in &guardians {
            let parsed = Address::parse(&address.to_string())?;
            if parsed.is_zero() {
                return Err(VmError::ForbiddenParam.into());
            }
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[guardians.as_slice().into()])?;
        Ok(())
    }

    fn validate_send_block_dynamic_plasma(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
        let guardians = self.unpack(&block.data)?;
        check_nominated_guardians(&guardians, params)
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let mut guardians = self.unpack(&send_block.data)?;

        if context.is_dynamic_plasma_spork_enforced() {
            check_nominated_guardians(&guardians, context.params())?;
        }

        let storage = context.storage();
        let liquidity_info =
            definition::get_liquidity_info_with_params(&*storage, context.params())?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        let mut security_info =
            definition::get_security_info_variable_with_params(&*storage, context.params())?;

        guardians.sort_by_key(ToString::to_string);

        let mut guardians_bytes = Vec::with_capacity(guardians.len() * 20);
        for g in &guardians {
            guardians_bytes.extend_from_slice(g.bytes());
        }
        let params_hash = crypto::hash_bytes(&guardians_bytes);
        let tc = time_challenge(
            context,
            self.method_name,
            &params_hash,
            security_info.administrator_delay,
        )?;
        if !tc.params_hash.is_zero() {
            return Ok(Vec::new());
        }

        security_info.guardians_votes = vec![Address::ZERO; guardians.len()];
        security_info.guardians = guardians;
        deal_with_err(security_info.save(&*storage));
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
    fn unpack(&self, data: &[u8]) -> VmResult<Address> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let address = self.unpack(&block.data)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let parsed = Address::parse(&address.to_string())?;
        if parsed.is_zero() {
            return Err(VmError::ForbiddenParam.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[address.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        let proposed_address = self.unpack(&send_block.data)?;

        let storage = context.storage();
        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&*storage, context.params())?;
        if !liquidity_info.administrator.is_zero() {
            return Err(VmError::NotEmergency.into());
        }

        let mut security_info =
            definition::get_security_info_variable_with_params(&*storage, context.params())?;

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
            context.is_dynamic_plasma_spork_enforced(),
        )?;

        if let Some(voted_address) = elected {
            liquidity_info.administrator = voted_address;
            let liquidity_info_variable = definition::encode_liquidity_info(&liquidity_info)?;
            deal_with_err(liquidity_info_variable.save(&*storage));
            security_info.guardians_votes.fill(Address::ZERO);
        }

        deal_with_err(security_info.save(&*storage));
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
) -> VmResult<Option<Address>> {
    if dp_enforced {
        let mut votes: HashMap<Address, usize> = HashMap::new();
        let threshold = guardians_len / 2;
        for &vote in guardian_votes {
            if !vote.is_zero() {
                let count = votes.entry(vote).or_insert(0);
                *count += 1;
                if *count > threshold {
                    let parsed = Address::parse(&vote.to_string())?;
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
                    let parsed = Address::parse(&vote.to_string())?;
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_LIQUIDITY
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_LIQUIDITY.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        ABI_LIQUIDITY.unpack_empty_method(self.method_name, &send_block.data)?;

        check_security_initialized(context)?;

        let storage = context.storage();
        let mut liquidity_info =
            definition::get_liquidity_info_with_params(&*storage, context.params())?;
        if send_block.address != liquidity_info.administrator {
            return Err(VmError::PermissionDenied.into());
        }

        liquidity_info.administrator = Address::ZERO;
        liquidity_info.is_halted = true;

        let liquidity_info_variable = definition::encode_liquidity_info(&liquidity_info)?;
        deal_with_err(liquidity_info_variable.save(&*storage));
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use zenon_abi::definition::{LiquidityInfo, MintParam, SET_TOKEN_TUPLE_METHOD_NAME};
    use zenon_abi::GoString;
    use zenon_chain::store::Account;
    use zenon_common::types::Hash;

    use super::*;
    use crate::embedded::implementation::group_a::test_support::make_test_env;
    use crate::vm_context::AccountVmContextImpl;

    fn new_test_liquidity_context() -> AccountVmContextImpl {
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
        let min_amounts = vec![BigInt::from(1000), BigInt::from(2000)];

        let mut send_block = AccountBlock {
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
            amount: BigInt::ZERO,
            ..Default::default()
        };

        let method = SetTokenTupleMethod {
            method_name: SET_TOKEN_TUPLE_METHOD_NAME,
        };
        // Legacy ValidateSendBlock passes (wrapping u32 == 10_000), while DP check & ReceiveBlock reject.
        assert!(method
            .validate_send_block(&mut send_block, ctx.params())
            .is_ok());
        assert!(method
            .validate_send_block_dynamic_plasma(&send_block, ctx.params())
            .unwrap_err()
            .is_vm_error(VmError::InvalidPercentages));
        assert!(method
            .receive_block(&mut ctx, &mut send_block)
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
        let min_amounts = vec![BigInt::from(1000), BigInt::from(2000)];

        let mut send_block = AccountBlock {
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
            amount: BigInt::ZERO,
            ..Default::default()
        };

        let method = SetTokenTupleMethod {
            method_name: SET_TOKEN_TUPLE_METHOD_NAME,
        };
        assert!(method
            .receive_block(&mut ctx, &mut send_block)
            .unwrap_err()
            .is_vm_error(VmError::InvalidPercentages));
    }

    fn seed_liquidity_reward_run(
        ctx: &AccountVmContextImpl,
        znn: [u32; 2],
        qsr: [u32; 2],
    ) -> Address {
        let first = ZenonTokenStandard::new(&[b"liq-1"]);
        let second = ZenonTokenStandard::new(&[b"liq-2"]);
        let info = LiquidityInfo {
            administrator: Address::ZERO,
            is_halted: false,
            znn_reward: BigInt::ZERO,
            qsr_reward: BigInt::ZERO,
            token_tuples: vec![
                TokenTuple {
                    token_standard: GoString::from(first.to_string()),
                    znn_percentage: znn[0],
                    qsr_percentage: qsr[0],
                    min_amount: BigInt::from(1),
                },
                TokenTuple {
                    token_standard: GoString::from(second.to_string()),
                    znn_percentage: znn[1],
                    qsr_percentage: qsr[1],
                    min_amount: BigInt::from(1),
                },
            ],
        };
        let variable = definition::encode_liquidity_info(&info).unwrap();
        variable.save(&*ctx.storage()).unwrap();

        let staker = Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz");
        LiquidityStakeEntry {
            amount: BigInt::from(10),
            token_standard: first,
            weighted_amount: BigInt::from(10),
            start_time: 0,
            revoke_time: 0,
            expiration_time: 100,
            stake_address: staker,
            id: Hash::from_hex("0000000000000000000000000000000000000000000000000000000000000001")
                .unwrap(),
        }
        .save(&*ctx.storage())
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
            let ctx = new_test_liquidity_context();
            seed_liquidity_reward_run(&ctx, znn, qsr);
            let err = compute_liquidity_stake_rewards_for_epoch(&ctx, 0).unwrap_err();
            assert!(
                err.is_vm_error(VmError::InvalidRewards),
                "{name}: expected InvalidRewards, got {err}"
            );
        }
    }

    /// 1:1 port of Go `liquidity_budget_guard_test.go::TestComputeLiquidityStakeRewards_ValidTuplesPayOut`.
    #[test]
    fn test_compute_liquidity_stake_rewards_valid_tuples_pay_out() {
        let ctx = new_test_liquidity_context();
        let staker = seed_liquidity_reward_run(&ctx, [5_000, 5_000], [5_000, 5_000]);
        let blocks = compute_liquidity_stake_rewards_for_epoch(&ctx, 0).unwrap();
        let (znn, qsr) = liquidity_reward_for_epoch(0);
        let half_znn = znn / 2;
        let half_qsr = qsr / 2;

        assert_eq!(blocks.len(), 2);
        for (i, (want_zts, want_amt)) in [
            (ZNN_TOKEN_STANDARD, &half_znn),
            (QSR_TOKEN_STANDARD, &half_qsr),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(blocks[i].to_address, TOKEN_CONTRACT);
            assert!(blocks[i].amount.is_zero());
            let param = MintParam::unpack(&blocks[i].data).unwrap();
            assert_eq!(param.token_standard, want_zts);
            assert_eq!(param.amount, *want_amt);
            assert_eq!(param.receive_address, LIQUIDITY_CONTRACT);
        }

        let deposit = definition::get_reward_deposit(&*ctx.storage(), &staker).unwrap();
        assert_eq!(deposit.znn, half_znn);
        assert_eq!(deposit.qsr, half_qsr);
    }
}
