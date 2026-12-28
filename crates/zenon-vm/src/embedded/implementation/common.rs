//! Shared embedded-contract machinery (`vm/embedded/implementation/common.go`).
//!
//! 1:1 port of Go `vm/embedded/implementation/common.go`:
//! - Update throttle (`can_perform_update`, `check_and_perform_update`)
//! - Epoch ratchet (`can_perform_epoch_update`, `check_and_perform_update_epoch`)
//! - Reward bookkeeping (`add_reward`, [`CollectRewardMethod`]) with little-endian
//!   `RewardDepositHistory` keys
//! - Registration QSR deposits (`check_and_consume_qsr`, [`DepositQsrMethod`],
//!   [`WithdrawQsrMethod`])
//! - Donations ([`DonateMethod`])
//! - Pillar voting ([`VoteByNameMethod`], [`VoteByProdAddressMethod`],
//!   `reject_expired_project_vote`)
//! - Bridge/Liquidity security & time challenges (`time_challenge`, `check_security_initialized`,
//!   `check_nominated_guardians`)

use std::collections::HashSet;

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{PlasmaTable, VmError};
use zenon_abi::definition::{
    self, is_community_spork_height_authorized, DefinitionError, LastEpochUpdate, PillarVote,
    RewardDeposit, SecurityInfoVariable, TimeChallengeInfo, ABI_COMMON, ABI_TOKEN,
    MINT_METHOD_NAME, VOTE_NOT_VALID,
};
use zenon_abi::GoString;
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Address, Hash, QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_common::{zdebug, zinfo};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

/// Checks whether the embedded contract can be updated (`common.CanPerformUpdate`).
///
/// Returns `Err(ExecError::Revert(VmError::UpdateTooRecent))` when fewer than
/// `params.update_min_num_momentums` momentums have elapsed since the last update.
pub fn can_perform_update(ctx: &EmbeddedVmCtx<'_>) -> ExecResult<()> {
    let momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
    let current_height = momentum.height;
    let last_update =
        definition::get_last_update(&ctx.storage()).map_err(ExecError::from_dwe_def)?;

    if last_update
        .height
        .saturating_add(ctx.params().update_min_num_momentums)
        <= current_height
    {
        Ok(())
    } else {
        Err(VmError::UpdateTooRecent.into())
    }
}

/// Checks whether an update is due and records the frontier momentum height as the new
/// `LastUpdateVariable` (`common.checkAndPerformUpdate`).
pub fn check_and_perform_update(ctx: &mut EmbeddedVmCtx<'_>) -> ExecResult<()> {
    can_perform_update(ctx)?;

    let mut last_update =
        definition::get_last_update(&ctx.storage()).map_err(ExecError::from_dwe_def)?;
    let momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
    zdebug!(target: targets::EMBEDDED, &format!("updating contract state: contract=common address={} current_height={} last_update_height={}", ctx.address(), momentum.height, last_update.height));

    last_update.height = momentum.height;
    last_update
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;
    Ok(())
}

/// Checks whether the embedded contract can settle the next reward epoch
/// (`common.CanPerformEpochUpdate`).
///
/// Returns `Err(ExecError::Revert(VmError::EpochUpdateTooRecent))` when the frontier momentum's
/// timestamp is earlier than `current_epoch_end_time + params.reward_time_limit`.
pub fn can_perform_epoch_update(
    ctx: &EmbeddedVmCtx<'_>,
    epoch: &LastEpochUpdate,
) -> ExecResult<()> {
    let next_epoch = epoch
        .last_epoch
        .checked_add(1)
        .and_then(|e| u64::try_from(e).ok())
        .ok_or_else(|| ExecError::vm_panic("epoch counter out of range"))?;
    let (_, current_epoch_end_time) = ctx.epoch_ticker().to_time(next_epoch);
    let frontier_momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

    let frontier_unix = frontier_momentum
        .timestamp
        .map(system_time_to_unix_secs)
        .unwrap_or(frontier_momentum.timestamp_unix as i64);
    let end_unix = system_time_to_unix_secs(current_epoch_end_time);

    if frontier_unix < end_unix.saturating_add(ctx.params().reward_time_limit) {
        return Err(VmError::EpochUpdateTooRecent.into());
    }
    Ok(())
}

/// Checks whether the next reward epoch is due, advances `epoch.last_epoch` by 1, and saves it
/// (`common.checkAndPerformUpdateEpoch`).
pub fn check_and_perform_update_epoch(
    ctx: &mut EmbeddedVmCtx<'_>,
    epoch: &mut LastEpochUpdate,
) -> ExecResult<()> {
    can_perform_epoch_update(ctx, epoch)?;
    epoch.last_epoch = epoch
        .last_epoch
        .checked_add(1)
        .ok_or_else(|| ExecError::vm_panic("epoch counter overflow"))?;
    epoch
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;
    Ok(())
}

/// Returns whether `v` fits an ABI `uint256`, i.e. `0 <= v < 2^256`.
///
/// [`I512`] arithmetic only fails past 512 bits, and ABI packing reduces anything else modulo
/// 2^256, so this must be tested before a value is stored.
#[must_use]
pub fn fits_u256(v: &I512) -> bool {
    !v.is_negative() && v.mag.try_narrow::<4>().is_some()
}

/// Reverts with `err` when `v` does not fit an ABI `uint256` and DynamicPlasmaSpork is active
/// (`abi_common.AddUint256` / `SubUint256`, go-zenon-v1 #160).
///
/// Before the spork the value is left alone and wraps modulo 2^256 when it is packed.
pub fn check_u256_after_spork(ctx: &EmbeddedVmCtx<'_>, v: &I512, err: VmError) -> ExecResult<()> {
    if !fits_u256(v) && ctx.is_dynamic_plasma_spork_enforced()? {
        return Err(err.into());
    }
    Ok(())
}

/// Credits `reward` to both the live `RewardDeposit` and the little-endian-keyed
/// `RewardDepositHistory` entry for `epoch` (`common.addReward`).
pub fn add_reward(
    ctx: &mut EmbeddedVmCtx<'_>,
    epoch: u64,
    reward: &RewardDeposit,
) -> ExecResult<()> {
    let mut deposit = definition::get_reward_deposit(&ctx.storage(), &reward.address)
        .map_err(ExecError::from_dwe_def)?;
    let mut his_deposit =
        definition::get_reward_deposit_history(&ctx.storage(), epoch, &reward.address)
            .map_err(ExecError::from_dwe_def)?;

    // Check all four sums before either record is written.
    for (total, add) in [
        (&mut deposit.znn, reward.znn),
        (&mut deposit.qsr, reward.qsr),
        (&mut his_deposit.znn, reward.znn),
        (&mut his_deposit.qsr, reward.qsr),
    ] {
        *total = total
            .checked_add(add)
            .ok_or_else(|| ExecError::vm_panic("reward deposit overflow"))?;
        check_u256_after_spork(ctx, total, VmError::InvalidTokenOrAmount)?;
    }

    deposit
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;
    his_deposit
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;
    Ok(())
}

/// Shared `CollectReward` embedded method (`common.CollectRewardMethod`).
#[derive(Debug, Clone, Copy)]
pub struct CollectRewardMethod {
    pub method_name: &'static str,
    pub plasma: u64,
}

impl EmbeddedMethod for CollectRewardMethod {
    fn get_plasma(&self, _plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(self.plasma)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_COMMON
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let repacked = ABI_COMMON
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, repacked))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        let _ = self.validate_send_block(send_block, ctx.params())?;

        let deposit = definition::get_reward_deposit(&ctx.storage(), &send_block.address)
            .map_err(ExecError::from_dwe_def)?;

        if deposit.znn.is_zero() && deposit.qsr.is_zero() {
            return Err(VmError::NothingToWithdraw.into());
        }

        let mut result = Vec::with_capacity(2);
        if deposit.znn.is_positive() {
            result.push(AccountBlock {
                address: send_block.to_address,
                to_address: TOKEN_CONTRACT,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: WireInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                data: ABI_TOKEN
                    .pack_method(
                        MINT_METHOD_NAME,
                        &[
                            ZNN_TOKEN_STANDARD.into(),
                            AbiValue::from(deposit.znn),
                            send_block.address.into(),
                        ],
                    )
                    .map_err(ExecError::from_dwe_abi)?,
                ..Default::default()
            });
        }
        if deposit.qsr.is_positive() {
            // Exact Go parity (`common.go:202`): `TokenStandard` on the mint call is
            // `ZnnTokenStandard` even when minting QSR (amount is 0).
            result.push(AccountBlock {
                address: send_block.to_address,
                to_address: TOKEN_CONTRACT,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: WireInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                data: ABI_TOKEN
                    .pack_method(
                        MINT_METHOD_NAME,
                        &[
                            QSR_TOKEN_STANDARD.into(),
                            AbiValue::from(deposit.qsr),
                            send_block.address.into(),
                        ],
                    )
                    .map_err(ExecError::from_dwe_abi)?,
                ..Default::default()
            });
        }

        deposit
            .delete(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        Ok(result)
    }
}

/// Checks that `owner_address` has at least `required_amount` QSR deposited and consumes it
/// (`common.checkAndConsumeQsr`).
pub fn check_and_consume_qsr(
    ctx: &mut EmbeddedVmCtx<'_>,
    owner_address: Address,
    required_amount: I512,
) -> ExecResult<()> {
    let mut qsr_deposit = definition::get_qsr_deposit(&ctx.storage(), &owner_address)
        .map_err(ExecError::from_dwe_def)?;

    if qsr_deposit.qsr < required_amount {
        return Err(VmError::NotEnoughDepositedQsr.into());
    }
    qsr_deposit.qsr = qsr_deposit
        .qsr
        .checked_sub(required_amount)
        .ok_or_else(|| ExecError::vm_panic("qsr deposit underflow"))?;

    if qsr_deposit.qsr.is_zero() {
        qsr_deposit
            .delete(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
    } else {
        qsr_deposit
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
    }

    Ok(())
}

/// Shared `DepositQsr` embedded method (`common.DepositQsrMethod`).
#[derive(Debug, Clone, Copy)]
pub struct DepositQsrMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for DepositQsrMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_COMMON
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.token_standard != QSR_TOKEN_STANDARD || !block.amount.is_positive() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let repacked = ABI_COMMON
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, repacked))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        let _ = self.validate_send_block(send_block, ctx.params())?;

        let send_amt = send_block
            .amount
            .as_u256()
            .map(|u| I512::from_uint(u.widen::<8>()))
            .ok_or_else(|| ExecError::vm_panic("deposit qsr amount exceeds U256"))?;
        let mut qsr_deposit = definition::get_qsr_deposit(&ctx.storage(), &send_block.address)
            .map_err(ExecError::from_dwe_def)?;
        qsr_deposit.qsr = qsr_deposit
            .qsr
            .checked_add(send_amt)
            .ok_or_else(|| ExecError::vm_panic("qsr deposit overflow"))?;
        check_u256_after_spork(ctx, &qsr_deposit.qsr, VmError::InvalidTokenOrAmount)?;
        qsr_deposit
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

/// Shared `WithdrawQsr` embedded method (`common.WithdrawQsrMethod`).
#[derive(Debug, Clone, Copy)]
pub struct WithdrawQsrMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for WithdrawQsrMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_COMMON
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let repacked = ABI_COMMON
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, repacked))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        let _ = self.validate_send_block(send_block, ctx.params())?;

        let qsr_deposit = definition::get_qsr_deposit(&ctx.storage(), &send_block.address)
            .map_err(ExecError::from_dwe_def)?;

        if qsr_deposit.qsr.is_zero() {
            return Err(VmError::NothingToWithdraw.into());
        }
        qsr_deposit
            .delete(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        Ok(vec![AccountBlock {
            address: send_block.to_address,
            to_address: qsr_deposit.address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_i512(qsr_deposit.qsr),
            token_standard: QSR_TOKEN_STANDARD,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

/// Shared `Donate` embedded method (`common.DonateMethod`).
#[derive(Debug, Clone, Copy)]
pub struct DonateMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for DonateMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_COMMON
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_positive() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let repacked = ABI_COMMON
            .pack_method(self.method_name, &[])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, repacked))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        let _ = self.validate_send_block(send_block, ctx.params())?;
        zinfo!(target: targets::EMBEDDED, &format!("received donation: contract=common embedded={} from_address={} zts={} amount={}", send_block.to_address, send_block.address, send_block.token_standard, send_block.amount));
        Ok(Vec::new())
    }
}

/// Returns `Err(ExecError::Revert(VmError::DataNonExistent))` when `id` belongs to a project
/// whose voting window (`params.accelerator_project_voting_period`) has elapsed
/// (`common.rejectExpiredProjectVote`).
///
/// Callers must gate on `ctx.is_dynamic_plasma_spork_enforced()?`.
pub fn reject_expired_project_vote(ctx: &EmbeddedVmCtx<'_>, id: Hash) -> ExecResult<()> {
    let project = match definition::get_project_entry(&ctx.storage(), id) {
        Ok(p) => p,
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => return Ok(()),
        Err(err) => {
            let exec_err = ExecError::from_dwe_def(err);
            if exec_err.is_local_fault() {
                return Err(exec_err);
            }
            return Ok(());
        }
    };
    let frontier_momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
    let frontier_unix = frontier_momentum
        .timestamp
        .map(system_time_to_unix_secs)
        .unwrap_or(frontier_momentum.timestamp_unix as i64);
    if project
        .creation_timestamp
        .saturating_add(ctx.params().accelerator_project_voting_period)
        < frontier_unix
    {
        return Err(VmError::DataNonExistent.into());
    }
    Ok(())
}

/// Shared `VoteByName` embedded method (`common.VoteByNameMethod`).
#[derive(Debug, Clone, Copy)]
pub struct VoteByNameMethod {
    pub method_name: &'static str,
}

impl VoteByNameMethod {
    /// Returns a zero fee (kept for Go API parity).
    pub fn fee(&self) -> ExecResult<U256> {
        Ok(U256::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> ExecResult<PillarVote> {
        let mut vals = ABI_COMMON
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let id = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_hash()
            .map_err(|_| VmError::UnpackError)?;
        let name = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_go_string()
            .map_err(|_| VmError::UnpackError)?;
        let vote = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u8()
            .map_err(|_| VmError::UnpackError)?;
        Ok(PillarVote { id, name, vote })
    }
}

impl EmbeddedMethod for VoteByNameMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        if param.vote >= VOTE_NOT_VALID {
            return Err(VmError::ForbiddenParam.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let repacked = ABI_COMMON
            .pack_method(
                self.method_name,
                &[
                    param.id.into(),
                    AbiValue::from(&param.name),
                    param.vote.into(),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, repacked))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        let _ = self.validate_send_block(send_block, ctx.params())?;

        let param = self.unpack(&send_block.data)?;

        definition::get_votable_hash(&ctx.storage(), param.id)
            .map_err(ExecError::from_revert_def)?;

        if ctx.is_dynamic_plasma_spork_enforced()? {
            reject_expired_project_vote(ctx, param.id)?;
        }

        let pillar_list = ctx.get_active_pillars()?;

        let found = pillar_list
            .iter()
            .any(|p| p.name == param.name && p.stake_address == send_block.address);
        if !found {
            zdebug!(target: targets::EMBEDDED, &format!("unable to find pillar: contract=common send_block_address={}", send_block.address));
            return Err(VmError::ForbiddenParam.into());
        }

        param
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("voted for hash: contract=common id={}", param.id));
        Ok(Vec::new())
    }
}

/// Shared `VoteByProdAddress` embedded method (`common.VoteByProdAddressMethod`).
#[derive(Debug, Clone, Copy)]
pub struct VoteByProdAddressMethod {
    pub method_name: &'static str,
}

impl VoteByProdAddressMethod {
    /// Returns a zero fee (kept for Go API parity).
    pub fn fee(&self) -> ExecResult<U256> {
        Ok(U256::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> ExecResult<(Hash, u8)> {
        let mut vals = ABI_COMMON
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let id = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_hash()
            .map_err(|_| VmError::UnpackError)?;
        let vote = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_u8()
            .map_err(|_| VmError::UnpackError)?;
        Ok((id, vote))
    }
}

impl EmbeddedMethod for VoteByProdAddressMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let (id, vote) = self.unpack(&block.data)?;
        if vote >= VOTE_NOT_VALID {
            return Err(VmError::ForbiddenParam.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let repacked = ABI_COMMON
            .pack_method(self.method_name, &[id.into(), vote.into()])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, repacked))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        let _ = self.validate_send_block(send_block, ctx.params())?;

        let (id, vote) = self.unpack(&send_block.data)?;

        definition::get_votable_hash(&ctx.storage(), id).map_err(ExecError::from_revert_def)?;

        if ctx.is_dynamic_plasma_spork_enforced()? {
            reject_expired_project_vote(ctx, id)?;
        }

        let pillar_list = ctx.get_active_pillars()?;

        let mut pillar_name: Option<GoString> = None;
        for pillar in &pillar_list {
            if pillar.block_producing_address == send_block.address {
                pillar_name = Some(pillar.name.clone());
                break;
            }
        }
        let Some(name) = pillar_name else {
            zdebug!(target: targets::EMBEDDED, &format!("unable to find pillar: contract=common send_block_address={}", send_block.address));
            return Err(VmError::ForbiddenParam.into());
        };

        let param = PillarVote { id, name, vote };
        param
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("voted for hash: contract=common id={}", param.id));
        Ok(Vec::new())
    }
}

/// Two-step time-challenge submission guard used by bridge and liquidity governance actions
/// (`common.TimeChallenge`).
pub fn time_challenge(
    ctx: &mut EmbeddedVmCtx<'_>,
    method_name: &str,
    hash: &[u8],
    delay: u64,
) -> ExecResult<TimeChallengeInfo> {
    let mut time_challenge_info =
        definition::get_time_challenge_info_variable(&ctx.storage(), method_name)
            .map_err(ExecError::from_revert_def)?
            .unwrap_or_else(|| TimeChallengeInfo {
                method_name: GoString::from(method_name),
                params_hash: Hash::ZERO,
                challenge_start_height: 0,
            });

    let params_hash = Hash::from_bytes(hash).map_err(|e| ExecError::vm_panic(e.to_string()))?;
    let momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

    if time_challenge_info.params_hash == params_hash {
        let start = time_challenge_info.challenge_start_height;
        // The sum used before the spork wraps, so a stored delay near 2^64 lets a challenge pass
        // at once.
        let not_due = if ctx.is_dynamic_plasma_spork_enforced()? {
            momentum.height <= start || momentum.height - start <= delay
        } else {
            start.wrapping_add(delay) >= momentum.height
        };
        if not_due {
            return Err(VmError::TimeChallengeNotDue.into());
        }
        // Challenge satisfied: reset params_hash to zero.
        time_challenge_info.params_hash = Hash::ZERO;
    } else {
        time_challenge_info.params_hash = params_hash;
        time_challenge_info.challenge_start_height = momentum.height;
    }

    time_challenge_info
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;
    Ok(time_challenge_info)
}

/// Checks that `sender` may govern sporks and plasma when its block is received (go-zenon-v1
/// `abi_common.CheckSporkAuthorityReceive`). The spork address of the genesis always may, also if
/// it is the community spork address, which else needs one of its windows.
pub fn check_spork_authority(ctx: &EmbeddedVmCtx<'_>, sender: Address) -> ExecResult<()> {
    let params = ctx.params();
    if params.spork_address == Some(sender) {
        return Ok(());
    }
    let frontier = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
    if sender == params.community_spork_address
        && is_community_spork_height_authorized(frontier.height, params)
    {
        return Ok(());
    }
    Err(VmError::PermissionDenied.into())
}

/// Returns the contract's security configuration, failing with
/// `Err(ExecError::Revert(VmError::SecurityNotInitialized))` while fewer than
/// `params.min_guardians` guardians are nominated (`common.CheckSecurityInitialized`).
pub fn check_security_initialized(ctx: &EmbeddedVmCtx<'_>) -> ExecResult<SecurityInfoVariable> {
    let security_info =
        definition::get_security_info_variable_with_params(&ctx.storage(), ctx.params())
            .map_err(ExecError::from_revert_def)?;
    if security_info.guardians.len() < ctx.params().min_guardians {
        return Err(VmError::SecurityNotInitialized.into());
    }
    Ok(security_info)
}

/// Stricter `NominateGuardians` validation gated on `DynamicPlasmaSpork` (issue #229;
/// `common.CheckNominatedGuardians`).
///
/// Rejects sets smaller than `params.min_guardians`, larger than `params.max_guardians`, or
/// containing duplicate addresses.
pub fn check_nominated_guardians(guardians: &[Address], params: &ProtocolParams) -> ExecResult<()> {
    if guardians.len() < params.min_guardians || guardians.len() > params.max_guardians {
        return Err(VmError::InvalidGuardians.into());
    }
    let mut seen = HashSet::with_capacity(guardians.len());
    for &g in guardians {
        if !seen.insert(g) {
            return Err(VmError::InvalidGuardians.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
    use zenon_abi::definition::{
        PillarInfo, Project, SecurityInfoVariable, VotableHash, COLLECT_REWARD_METHOD_NAME,
        DEPOSIT_QSR_METHOD_NAME, DONATE_METHOD_NAME, VOTE_BY_NAME_METHOD_NAME,
        VOTE_BY_PROD_ADDRESS_METHOD_NAME, WITHDRAW_QSR_METHOD_NAME,
    };
    use zenon_chain::momentum::MomentumStore;
    use zenon_chain::store::CacheReader;
    use zenon_chain::ChainError;
    use zenon_common::storage::{KvRead, MemKv};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        HashHeight, ImplementedSpork, PillarDelegationDetail, PILLAR_CONTRACT,
    };
    use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
    use zenon_nom::Momentum as NomMomentum;
    use zenon_store::{FlatOverlay, StateView};

    use super::*;

    struct TestPillarReader {
        ticker: Arc<dyn Ticker>,
    }

    impl PillarReader for TestPillarReader {
        fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError> {
            Ok(HashMap::new())
        }

        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            Arc::clone(&self.ticker)
        }

        fn epoch_stats(&self, _: u64) -> Result<Option<EpochStats>, ConsensusError> {
            Ok(None)
        }

        fn get_pillar_delegations_by_epoch(
            &self,
            _: u64,
        ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
            Ok(HashMap::new())
        }
    }

    struct DynamicPlasmaCache {
        dp_active: bool,
    }

    impl CacheReader for DynamicPlasmaCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }

        fn get_stake_beneficial_amount(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }

        fn get_chain_plasma(&self, _: Address) -> Result<U256, ChainError> {
            Ok(U256::ZERO)
        }

        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(self.dp_active && *spork == ProtocolParams::default().spork_ids.dynamic_plasma)
        }
    }

    fn make_ctx_with_pillars(
        height: u64,
        ts_unix: u64,
        dp_active: bool,
        pillars: &[PillarInfo],
        params: Arc<ProtocolParams>,
    ) -> EmbeddedVmCtx<'static> {
        let mut m = NomMomentum {
            height,
            timestamp_unix: ts_unix,
            ..Default::default()
        };
        m.hash = m.compute_hash();
        m.ensure_cache();

        let mut mom_store_mem = MomentumStore::with_params(None, MemKv::new(), Arc::clone(&params));
        let raw_m = m.serialize().unwrap();
        mom_store_mem.set_frontier(m.identifier(), &raw_m).unwrap();
        {
            let mut pillar_storage = mom_store_mem.account_storage_mut(PILLAR_CONTRACT);
            for p in pillars {
                p.save(&mut pillar_storage).unwrap();
            }
        }
        let mom_kv: Arc<dyn KvRead + Send + Sync> = Arc::new(mom_store_mem.into_inner());
        let mom_store = MomentumStore::with_params(None, mom_kv, Arc::clone(&params));

        let ticker: Arc<dyn Ticker> = Arc::new(new_ticker(
            unix_secs_to_system_time(1_000),
            Duration::from_secs(100),
        ));
        let reader: Arc<dyn PillarReader> = Arc::new(TestPillarReader { ticker });
        let cache: Arc<dyn CacheReader> = Arc::new(DynamicPlasmaCache { dp_active });

        EmbeddedVmCtx::new(
            PILLAR_CONTRACT,
            FlatOverlay::for_nom(StateView::Empty),
            mom_store,
            cache,
            reader,
            params,
        )
    }

    fn make_ctx(height: u64, ts_unix: u64, params: Arc<ProtocolParams>) -> EmbeddedVmCtx<'static> {
        make_ctx_with_pillars(height, ts_unix, false, &[], params)
    }

    #[test]
    fn reward_deposit_and_collect_and_le_history_key() {
        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let mut ctx = make_ctx(10, 2_000, Arc::clone(&params));

        let reward = RewardDeposit {
            address: user,
            znn: I512::from_u64(500),
            qsr: I512::from_u64(250),
        };
        add_reward(&mut ctx, 7, &reward).unwrap();

        // Verify LE epoch history storage key (`[132] || address[20] || le_u64(7)`).
        let expected_key = definition::get_reward_deposit_history_entry_key(7, &user);
        assert_eq!(&expected_key[1 + 20..], &7u64.to_le_bytes());
        let hist = definition::get_reward_deposit_history(&ctx.storage(), 7, &user).unwrap();
        assert_eq!(hist.znn, I512::from_u64(500));
        assert_eq!(hist.qsr, I512::from_u64(250));

        let method = CollectRewardMethod {
            method_name: COLLECT_REWARD_METHOD_NAME,
            plasma: ALPHANET_PLASMA_TABLE.embedded_simple,
        };
        let send = AccountBlock {
            address: user,
            to_address: PILLAR_CONTRACT,
            data: ABI_COMMON.pack_method_panic(COLLECT_REWARD_METHOD_NAME, &[]),
            ..Default::default()
        };
        let descendants = method.receive_block(&mut ctx, &send).unwrap();
        assert_eq!(descendants.len(), 2);
        assert_eq!(descendants[0].to_address, TOKEN_CONTRACT);
        assert_eq!(descendants[0].token_standard, ZNN_TOKEN_STANDARD);
        assert_eq!(descendants[1].to_address, TOKEN_CONTRACT);
        assert_eq!(descendants[1].token_standard, ZNN_TOKEN_STANDARD);

        // Second claim fails with NothingToWithdraw
        let err = method.receive_block(&mut ctx, &send).unwrap_err();
        assert!(err.is_vm_error(VmError::NothingToWithdraw));
    }

    #[test]
    fn deposit_consume_withdraw_qsr_and_donate() {
        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let mut ctx = make_ctx(10, 2_000, params);

        let dep = DepositQsrMethod {
            method_name: DEPOSIT_QSR_METHOD_NAME,
        };
        let dep_send = AccountBlock {
            address: user,
            to_address: PILLAR_CONTRACT,
            amount: WireInt::from_u64(100),
            token_standard: QSR_TOKEN_STANDARD,
            data: ABI_COMMON.pack_method_panic(DEPOSIT_QSR_METHOD_NAME, &[]),
            ..Default::default()
        };
        assert!(dep.receive_block(&mut ctx, &dep_send).unwrap().is_empty());

        assert!(check_and_consume_qsr(&mut ctx, user, I512::from_u64(101))
            .unwrap_err()
            .is_vm_error(VmError::NotEnoughDepositedQsr));
        check_and_consume_qsr(&mut ctx, user, I512::from_u64(40)).unwrap();

        let wd = WithdrawQsrMethod {
            method_name: WITHDRAW_QSR_METHOD_NAME,
        };
        let wd_send = AccountBlock {
            address: user,
            to_address: PILLAR_CONTRACT,
            amount: WireInt::ZERO,
            data: ABI_COMMON.pack_method_panic(WITHDRAW_QSR_METHOD_NAME, &[]),
            ..Default::default()
        };
        let out = wd.receive_block(&mut ctx, &wd_send).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].amount, WireInt::from_u64(60));
        assert_eq!(out[0].token_standard, QSR_TOKEN_STANDARD);
        assert!(wd
            .receive_block(&mut ctx, &wd_send)
            .unwrap_err()
            .is_vm_error(VmError::NothingToWithdraw));

        let donate = DonateMethod {
            method_name: DONATE_METHOD_NAME,
        };
        let zero_donate = AccountBlock {
            address: user,
            to_address: PILLAR_CONTRACT,
            amount: WireInt::ZERO,
            data: ABI_COMMON.pack_method_panic(DONATE_METHOD_NAME, &[]),
            ..Default::default()
        };
        assert!(donate
            .receive_block(&mut ctx, &zero_donate)
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));
    }

    #[test]
    fn update_throttle_epoch_ratchet_time_challenge_and_guardians() {
        let params = Arc::new(
            ProtocolParams::alphanet()
                .with_update_min_num_momentums(10)
                .with_reward_time_limit(50)
                .with_guardian_bounds(2, 4),
        );

        // Update throttle uses params.update_min_num_momentums
        let ctx_early = make_ctx(9, 1_100, Arc::clone(&params));
        assert!(can_perform_update(&ctx_early)
            .unwrap_err()
            .is_vm_error(VmError::UpdateTooRecent));

        let mut ctx_due = make_ctx(10, 1_100, Arc::clone(&params));
        check_and_perform_update(&mut ctx_due).unwrap();
        assert!(can_perform_update(&ctx_due)
            .unwrap_err()
            .is_vm_error(VmError::UpdateTooRecent));

        // Epoch ratchet: epoch 0 ends at 1_000 + 100 = 1_100; reward_time_limit = 50 -> due at 1_150
        let mut epoch = LastEpochUpdate { last_epoch: -1 };
        let ctx_too_soon = make_ctx(10, 1_149, Arc::clone(&params));
        assert!(can_perform_epoch_update(&ctx_too_soon, &epoch)
            .unwrap_err()
            .is_vm_error(VmError::EpochUpdateTooRecent));

        let mut ctx_epoch_due = make_ctx(10, 1_150, Arc::clone(&params));
        check_and_perform_update_epoch(&mut ctx_epoch_due, &mut epoch).unwrap();
        assert_eq!(epoch.last_epoch, 0);

        // Time challenge strictly requires > delay momentums
        let h = Hash::new(b"params");
        let tc1 = time_challenge(&mut ctx_due, "Halt", h.bytes(), 5).unwrap();
        assert_eq!(tc1.params_hash, h);
        assert_eq!(tc1.challenge_start_height, 10);
        // At height 10 (10 + 5 >= 10) -> ErrTimeChallengeNotDue
        assert!(time_challenge(&mut ctx_due, "Halt", h.bytes(), 5)
            .unwrap_err()
            .is_vm_error(VmError::TimeChallengeNotDue));

        // Guardians validation
        let a1 = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let a2 = Address::parse("z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p").unwrap();
        assert!(check_nominated_guardians(&[a1], &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert!(check_nominated_guardians(&[a1, a1], &params)
            .unwrap_err()
            .is_vm_error(VmError::InvalidGuardians));
        assert!(check_nominated_guardians(&[a1, a2], &params).is_ok());
    }

    #[test]
    fn pillar_voting_expired_project_and_security_init() {
        let stake_addr = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let prod_addr = Address::parse("z1qqmqp40duzvtxvg7dwxph7724mq63t3mru297p").unwrap();
        let mut custom_params = ProtocolParams::alphanet().with_guardian_bounds(2, 5);
        custom_params.accelerator_project_voting_period = 100;
        let params = Arc::new(custom_params);

        let pillar = PillarInfo {
            name: GoString::from("AlphaPillar"),
            block_producing_address: prod_addr,
            reward_withdraw_address: stake_addr,
            stake_address: stake_addr,
            amount: I512::ZERO,
            registration_time: 0,
            revoke_time: 0,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
            pillar_type: 0,
        };

        // Active project at t=1050 (creation=1000, voting_period=100 -> expires after 1100)
        let project_id = Hash::new(b"proj-1");
        let project = Project {
            id: project_id,
            owner: stake_addr,
            name: GoString::from("P1"),
            description: GoString::from("desc"),
            url: GoString::from("https://example.com"),
            znn_funds_needed: I512::ZERO,
            qsr_funds_needed: I512::ZERO,
            creation_timestamp: 1_000,
            last_update_timestamp: 1_000,
            status: 0,
            phase_ids: Vec::new(),
        };

        let mut ctx = make_ctx_with_pillars(
            20,
            1_050,
            true,
            std::slice::from_ref(&pillar),
            Arc::clone(&params),
        );
        VotableHash {
            id: project_id,
            exists: true,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();
        project.save(&mut ctx.storage_mut()).unwrap();

        // VoteByName succeeds for stake_addr
        let by_name = VoteByNameMethod {
            method_name: VOTE_BY_NAME_METHOD_NAME,
        };
        let send_name = AccountBlock {
            address: stake_addr,
            to_address: PILLAR_CONTRACT,
            data: ABI_COMMON.pack_method_panic(
                VOTE_BY_NAME_METHOD_NAME,
                &[
                    project_id.into(),
                    AbiValue::from(&GoString::from("AlphaPillar")),
                    0u8.into(),
                ],
            ),
            ..Default::default()
        };
        by_name.receive_block(&mut ctx, &send_name).unwrap();

        // VoteByProdAddress succeeds for prod_addr, fails for wrong caller
        let by_prod = VoteByProdAddressMethod {
            method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
        };
        let send_prod = AccountBlock {
            address: prod_addr,
            to_address: PILLAR_CONTRACT,
            data: ABI_COMMON.pack_method_panic(
                VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                &[project_id.into(), 1u8.into()],
            ),
            ..Default::default()
        };
        by_prod.receive_block(&mut ctx, &send_prod).unwrap();

        let mut wrong_caller = send_prod.clone();
        wrong_caller.address = stake_addr;
        assert!(by_prod
            .receive_block(&mut ctx, &wrong_caller)
            .unwrap_err()
            .is_vm_error(VmError::ForbiddenParam));

        // Expired project at t=1101 rejected when DP spork is active
        let mut ctx_expired = make_ctx_with_pillars(
            20,
            1_101,
            true,
            std::slice::from_ref(&pillar),
            Arc::clone(&params),
        );
        VotableHash {
            id: project_id,
            exists: true,
        }
        .save(&mut ctx_expired.storage_mut())
        .unwrap();
        project.save(&mut ctx_expired.storage_mut()).unwrap();
        assert!(by_name
            .receive_block(&mut ctx_expired, &send_name)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));
        assert!(by_prod
            .receive_block(&mut ctx_expired, &send_prod)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));

        // Security initialization guard
        assert!(check_security_initialized(&ctx)
            .unwrap_err()
            .is_vm_error(VmError::SecurityNotInitialized));
        let sec = SecurityInfoVariable {
            guardians: vec![stake_addr, prod_addr],
            guardians_votes: Vec::new(),
            administrator_delay: 10,
            soft_delay: 5,
        };
        sec.save(&mut ctx.storage_mut()).unwrap();
        assert_eq!(check_security_initialized(&ctx).unwrap().guardians.len(), 2);

        // Regression (#222 #3): extreme epoch / project / reward_time_limit values never panic
        // and DonateMethod rejects negative amounts.
        let mut extreme_params = ProtocolParams::alphanet();
        extreme_params.reward_time_limit = i64::MAX;
        extreme_params.accelerator_project_voting_period = i64::MAX;
        let mut ctx_extreme = make_ctx(10, 2_000, Arc::new(extreme_params));
        assert!(can_perform_epoch_update(
            &ctx_extreme,
            &LastEpochUpdate {
                last_epoch: i64::MAX
            }
        )
        .is_err());
        assert!(
            can_perform_epoch_update(&ctx_extreme, &LastEpochUpdate { last_epoch: -2 }).is_err()
        );
        assert!(
            can_perform_epoch_update(&ctx_extreme, &LastEpochUpdate { last_epoch: -1 })
                .unwrap_err()
                .is_vm_error(VmError::EpochUpdateTooRecent)
        );

        let extreme_proj_id = Hash::new(b"extreme-proj");
        let extreme_proj = Project {
            id: extreme_proj_id,
            owner: stake_addr,
            name: GoString::from("Extreme"),
            description: GoString::from("desc"),
            url: GoString::from("https://example.com"),
            znn_funds_needed: I512::ZERO,
            qsr_funds_needed: I512::ZERO,
            creation_timestamp: i64::MAX,
            last_update_timestamp: i64::MAX,
            status: 0,
            phase_ids: Vec::new(),
        };
        extreme_proj.save(&mut ctx_extreme.storage_mut()).unwrap();
        assert!(reject_expired_project_vote(&ctx_extreme, extreme_proj_id).is_ok());

        let donate = DonateMethod {
            method_name: DONATE_METHOD_NAME,
        };
        let neg_donate = AccountBlock {
            address: stake_addr,
            to_address: PILLAR_CONTRACT,
            amount: WireInt::from_i64(-1),
            data: ABI_COMMON.pack_method_panic(DONATE_METHOD_NAME, &[]),
            ..Default::default()
        };
        assert!(donate
            .validate_send_block(&neg_donate, &ProtocolParams::default())
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));
    }
}
