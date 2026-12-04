//! Stake embedded-contract implementation (`Stake`, `Cancel`, `Update`).
//!
//! 1:1 port of Go `vm/embedded/implementation/stake.go`, including Bend fault-injection hooks
//! `stake-cancel-keeps-amount` and `stake-cancel-twice-after-spork` strictly gated behind
//! `#[cfg(feature = "bend-faults")]`.

use zenon_abi::constants::{stake_qsr_reward_per_epoch, PlasmaTable, VmError, STAKE_MIN_AMOUNT};
use zenon_abi::definition::{self, DefinitionError, RewardDeposit, StakeInfo, ABI_STAKE};
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U512, U768};
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Hash, STAKE_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_common::{zdebug, zerror};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::implementation::common::{
    add_reward, check_and_perform_update, check_and_perform_update_epoch,
};
use crate::embedded::implementation::group_b::wire_int_to_i512;
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

/// Computes the duration-weighted stake amount
/// `floor((9 + staking_time / stake_time_unit_sec) * amount / 10)` in [`I512`] (`docs/NUMERIC_BOUNDS.md`
/// rows #160–#162).
///
/// The result can reach 257 bits when `amount > 2^256 / 2.1`; it is intentionally kept wide in
/// [`I512`] and reduced modulo `2^256` ONLY at the ABI serialization boundary (`abi::pack`).
pub fn get_weighted_stake_amount(
    amount: I512,
    staking_time: i64,
    stake_time_unit_sec: i64,
) -> ExecResult<I512> {
    if stake_time_unit_sec == 0 {
        return Ok(I512::ZERO);
    }
    let units = i128::from(staking_time) / i128::from(stake_time_unit_sec);
    let factor = I512::from_i128(9i128 + units);
    let weighted = factor
        .checked_mul(amount)
        .ok_or_else(|| ExecError::vm_panic("weighted stake amount overflow"))?;
    weighted
        .floor_div(I512::from_u64(10))
        .ok_or_else(|| ExecError::vm_panic("weighted stake amount division overflow"))
}

/// `Stake` embedded method (`implementation.StakeMethod`): locks ZNN for a chosen duration in
/// exchange for a weighted share of epoch QSR rewards.
#[derive(Debug, Clone, Copy)]
pub struct StakeMethod {
    pub method_name: &'static str,
}

impl StakeMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<i64> {
        let mut vals = ABI_STAKE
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

impl EmbeddedMethod for StakeMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let stake_time = self.unpack(&block.data)?;

        if block.amount < WireInt::from_u256(STAKE_MIN_AMOUNT)
            || block.token_standard != ZNN_TOKEN_STANDARD
        {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if stake_time < params.stake_time_min_sec
            || stake_time > params.stake_time_max_sec
            || params.stake_time_unit_sec <= 0
            || stake_time % params.stake_time_unit_sec != 0
        {
            return Err(VmError::InvalidStakingPeriod.into());
        }

        let packed = ABI_STAKE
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
            .map_err(|err| ExecError::vm_panic(err.to_string()))?;
        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let start_time = system_time_to_unix_secs(momentum.timestamp_time());

        let amount = wire_int_to_i512(&send_block.amount)?;
        let weighted_amount =
            get_weighted_stake_amount(amount, stake_time, ctx.params().stake_time_unit_sec)?;

        let stake_info = StakeInfo {
            amount,
            weighted_amount,
            start_time,
            revoke_time: 0,
            expiration_time: start_time.saturating_add(stake_time),
            stake_address: send_block.address,
            id: send_block.hash,
        };

        stake_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("created stake entry: contract=stake id={} owner={} amount={} weighted_amount={} duration_in_days={}", stake_info.id, stake_info.stake_address, stake_info.amount, stake_info.weighted_amount, stake_time / 24 / 60 / 60));
        Ok(Vec::new())
    }
}

/// `Cancel` embedded method (`implementation.CancelStakeMethod`): revokes an expired stake entry
/// and refunds the locked ZNN.
#[derive(Debug, Clone, Copy)]
pub struct CancelStakeMethod {
    pub method_name: &'static str,
}

impl CancelStakeMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<Hash> {
        let mut vals = ABI_STAKE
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

impl EmbeddedMethod for CancelStakeMethod {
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

        let packed = ABI_STAKE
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
            .map_err(|err| ExecError::vm_panic(err.to_string()))?;
        let mut stake_info =
            match definition::get_stake_info(&ctx.storage(), id, send_block.address) {
                Ok(info) => info,
                Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                    return Err(VmError::DataNonExistent.into());
                }
                Err(err) => return Err(ExecError::from_dwe_def(err)),
            };

        if stake_info.revoke_time != 0
            && ctx.is_dynamic_plasma_spork_enforced()?
            && !bend_faults::is_fault_armed(bend_faults::STAKE_CANCEL_TWICE_AFTER_SPORK)
        {
            return Err(VmError::StakeAlreadyRevoked.into());
        }

        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        if stake_info.expiration_time > now {
            return Err(VmError::RevokeNotDue.into());
        }

        let amount = stake_info.amount;
        stake_info.revoke_time = now;
        // Signal that the amount has been received, to future-proof.
        if !bend_faults::is_fault_armed(bend_faults::STAKE_CANCEL_KEEPS_AMOUNT) {
            stake_info.amount = I512::ZERO;
        }
        stake_info
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        zdebug!(target: targets::EMBEDDED, &format!("revoked stake entry: contract=stake id={} owner={} start_time={} revoke_time={}", stake_info.id, stake_info.stake_address, stake_info.start_time, stake_info.revoke_time));

        Ok(vec![AccountBlock {
            address: STAKE_CONTRACT,
            to_address: stake_info.stake_address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_i512(amount),
            token_standard: ZNN_TOKEN_STANDARD,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

/// `Update` embedded method (`implementation.UpdateEmbeddedStakeMethod`): settles due stake reward
/// epochs.
#[derive(Debug, Clone, Copy)]
pub struct UpdateEmbeddedStakeMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdateEmbeddedStakeMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_STAKE
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_STAKE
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
        check_and_perform_update(ctx)?;
        update_stake_rewards(ctx)?;
        Ok(Vec::new())
    }
}

/// Weighted stake amount accumulated over `[start_time, end_time]` in [`U512`]
/// (`docs/NUMERIC_BOUNDS.md` row #163).
pub(crate) fn get_weighted_stake(
    info: &StakeInfo,
    start_time: i64,
    end_time: i64,
) -> ExecResult<U512> {
    let start = start_time.max(info.start_time);
    let end = if info.revoke_time != 0 {
        end_time.min(info.revoke_time)
    } else {
        end_time
    };

    if start >= end {
        return Ok(U512::ZERO);
    }
    if info.weighted_amount.is_negative() {
        return Err(ExecError::vm_panic("negative stake weighted_amount"));
    }
    let duration = (i128::from(end) - i128::from(start)) as u128;
    U512::from_u128(duration)
        .checked_mul(info.weighted_amount.mag)
        .ok_or_else(|| ExecError::vm_panic("weighted stake product overflow"))
}

pub(crate) fn compute_stake_rewards_for_epoch(
    ctx: &mut EmbeddedVmCtx<'_>,
    epoch: u64,
) -> ExecResult<()> {
    let (start_t, end_t) = ctx.epoch_ticker().to_time(epoch);
    let start_unix = system_time_to_unix_secs(start_t);
    let end_unix = system_time_to_unix_secs(end_t);

    let total_amount = stake_qsr_reward_per_epoch(epoch);
    let mut entries: Vec<StakeInfo> = Vec::new();
    definition::iterate_stake_entries(&ctx.storage(), |stake_info| {
        entries.push(stake_info);
        Ok(())
    })
    .map_err(ExecError::from_dwe_def)?;

    let mut cumulated_stake = U512::ZERO;
    let mut weighted_per_entry: Vec<U512> = Vec::with_capacity(entries.len());
    for stake_info in &entries {
        let weighted = get_weighted_stake(stake_info, start_unix, end_unix)?;
        cumulated_stake = cumulated_stake
            .checked_add(weighted)
            .ok_or_else(|| ExecError::vm_panic("cumulated stake overflow"))?;
        weighted_per_entry.push(weighted);
    }

    zdebug!(target: targets::EMBEDDED, &format!("updating stake reward: contract=stake epoch={} total_reward={} cumulated_stake={} start_time={} end_time={}", epoch, total_amount, cumulated_stake, start_unix, end_unix));

    if cumulated_stake.is_zero() {
        // Nothing to distribute, but from DynamicPlasmaSpork entries revoked
        // before endTime still leave storage during this epoch's update.
        if ctx.is_dynamic_plasma_spork_enforced()? {
            for stake_info in &entries {
                if stake_info.revoke_time != 0 && stake_info.revoke_time < end_unix {
                    zdebug!(target: targets::EMBEDDED, &format!("deleted stake entry: contract=stake id={} revoke_time={}", stake_info.id, stake_info.revoke_time));
                    stake_info
                        .delete(&mut ctx.storage_mut())
                        .map_err(ExecError::from_dwe_def)?;
                }
            }
        }
        return Ok(());
    }

    // `total_amount * weighted` can reach up to 529 bits in adversarial stake epochs
    // (`docs/NUMERIC_BOUNDS.md` rows #164–#165); compute exact 768-bit `U768` numerator/divisor.
    let denom: U768 = cumulated_stake.widen::<12>();
    for (stake_info, weighted) in entries.into_iter().zip(weighted_per_entry) {
        let num: U768 = total_amount.widening_mul_into::<8, 12>(weighted);
        let (q, _) = num
            .checked_div_rem(denom)
            .ok_or_else(|| ExecError::vm_panic("zero cumulated stake"))?;
        let reward_u512 = q
            .try_narrow::<8>()
            .ok_or_else(|| ExecError::vm_panic("stake reward exceeds U512"))?;
        let reward = I512::from_uint(reward_u512);

        add_reward(
            ctx,
            epoch,
            &RewardDeposit {
                address: stake_info.stake_address,
                znn: I512::ZERO,
                qsr: reward,
            },
        )?;

        zdebug!(target: targets::EMBEDDED, &format!("giving rewards: contract=stake address={} id={} epoch={} qsr_amount={}", stake_info.stake_address, stake_info.id, epoch, reward));

        if stake_info.revoke_time != 0 && stake_info.revoke_time < end_unix {
            zdebug!(target: targets::EMBEDDED, &format!("deleted stake entry: contract=stake id={} revoke_time={}", stake_info.id, stake_info.revoke_time));
            stake_info
                .delete(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }
    }

    Ok(())
}

pub(crate) fn update_stake_rewards(ctx: &mut EmbeddedVmCtx<'_>) -> ExecResult<()> {
    let mut last_epoch =
        definition::get_last_epoch_update(&ctx.storage()).map_err(ExecError::from_dwe_def)?;

    // The Dynamic Plasma spork gates the per-call epoch bound. Before the
    // spork the loop is unbounded for consensus compatibility with
    // historical state; after the spork at most MaxRewardEpochsPerCall
    // epochs settle per receive.
    let max_epochs: usize = if ctx.is_dynamic_plasma_spork_enforced()? {
        ctx.params().max_reward_epochs_per_call
    } else {
        i32::MAX as usize
    };

    for _ in 0..max_epochs {
        match check_and_perform_update_epoch(ctx, &mut last_epoch) {
            Ok(()) => {}
            Err(err) if err.is_vm_error(VmError::EpochUpdateTooRecent) => {
                zdebug!(target: targets::EMBEDDED, &format!("invalid update - rewards not due yet: contract=stake epoch={}", last_epoch.last_epoch.saturating_add(1)));
                return Ok(());
            }
            Err(err) => {
                zerror!(target: targets::EMBEDDED, &format!("unknown panic: contract=stake reason={}", err));
                return Err(err);
            }
        }
        compute_stake_rewards_for_epoch(ctx, last_epoch.last_epoch as u64)?;
    }
    if max_epochs != i32::MAX as usize {
        zdebug!(target: targets::EMBEDDED, &format!("reward update capped by MaxRewardEpochsPerCall: contract=stake last_settled={}", last_epoch.last_epoch));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use zenon_abi::constants::{ALPHANET_PLASMA_TABLE, DECIMALS, MAX_REWARD_EPOCHS_PER_CALL};
    use zenon_abi::definition::{LastEpochUpdate, CANCEL_STAKE_METHOD_NAME, STAKE_METHOD_NAME};
    use zenon_common::math::U256;
    use zenon_common::types::{Address, QSR_TOKEN_STANDARD};

    use crate::embedded::implementation::group_b::test_helpers::GroupBTestHarness;
    use crate::embedded::SporkFlags;

    use super::*;

    fn new_stake_harness(timestamp_unix: i64, dp_enforced: bool) -> GroupBTestHarness {
        let mut flags = SporkFlags::HTLC;
        if dp_enforced {
            flags |= SporkFlags::DYNAMIC_PLASMA;
        }
        GroupBTestHarness::new(STAKE_CONTRACT, timestamp_unix, 10, SporkFlags(flags))
    }

    fn seed_stake_entry(h: &mut GroupBTestHarness, start_time: i64) {
        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let entry = StakeInfo {
            stake_address: addr,
            amount: I512::from_u64(100),
            start_time,
            revoke_time: 0,
            expiration_time: start_time + 1_000_000,
            id: Hash::from_hex("0000000000000000000000000000000000000000000000000000000000000001")
                .unwrap(),
            weighted_amount: I512::from_u64(100),
        };
        entry.save(&mut h.ctx.storage_mut()).unwrap();
    }

    #[test]
    fn stake_and_cancel_pre_and_post_spork() {
        let stake_method = StakeMethod {
            method_name: STAKE_METHOD_NAME,
        };
        let cancel_method = CancelStakeMethod {
            method_name: CANCEL_STAKE_METHOD_NAME,
        };
        assert_eq!(
            stake_method.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple
        );
        assert_eq!(
            cancel_method.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_w_withdraw
        );

        let staker = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let unit = ProtocolParams::alphanet().stake_time_unit_sec;

        // Invalid token, below minimum, and invalid duration rejected.
        let mut bad = AccountBlock {
            address: staker,
            token_standard: QSR_TOKEN_STANDARD,
            amount: WireInt::from_u64(DECIMALS as u64),
            data: ABI_STAKE.pack_method_panic(STAKE_METHOD_NAME, &[unit.into()]),
            ..Default::default()
        };
        assert!(stake_method
            .validate_send_block(&bad, &ProtocolParams::alphanet())
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        bad.token_standard = ZNN_TOKEN_STANDARD;
        bad.data = ABI_STAKE.pack_method_panic(STAKE_METHOD_NAME, &[(unit + 1).into()]);
        assert!(stake_method
            .validate_send_block(&bad, &ProtocolParams::alphanet())
            .unwrap_err()
            .is_vm_error(VmError::InvalidStakingPeriod));

        // Pre-spork: stake -> early cancel refused -> due cancel succeeds -> second cancel pays 0.
        let mut h = new_stake_harness(1_000, false);
        let stake_id = Hash::new(b"stake-1");
        let stake_blk = AccountBlock {
            address: staker,
            hash: stake_id,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u64((5 * DECIMALS) as u64),
            data: ABI_STAKE.pack_method_panic(STAKE_METHOD_NAME, &[(2 * unit).into()]),
            ..Default::default()
        };
        assert!(stake_method
            .receive_block(&mut h.ctx, &stake_blk)
            .unwrap()
            .is_empty());

        let info = definition::get_stake_info(&h.ctx.storage(), stake_id, staker).unwrap();
        // (9 + 2) * 5 ZNN / 10 = 5.5 ZNN
        assert_eq!(
            info.weighted_amount,
            I512::from_u64((55 * DECIMALS / 10) as u64)
        );

        let cancel_blk = AccountBlock {
            address: staker,
            amount: WireInt::ZERO,
            data: ABI_STAKE.pack_method_panic(CANCEL_STAKE_METHOD_NAME, &[stake_id.into()]),
            ..Default::default()
        };
        assert!(cancel_method
            .receive_block(&mut h.ctx, &cancel_blk)
            .unwrap_err()
            .is_vm_error(VmError::RevokeNotDue));

        h.set_time(1_000 + 2 * unit);
        let first = cancel_method
            .receive_block(&mut h.ctx, &cancel_blk)
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].amount, WireInt::from_u64((5 * DECIMALS) as u64));

        // Pre-spork second cancel succeeds with amount 0.
        let second = cancel_method
            .receive_block(&mut h.ctx, &cancel_blk)
            .unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].amount, WireInt::ZERO);

        // Post-spork second cancel rejected with StakeAlreadyRevoked.
        h.set_dp_enforced(true);
        assert!(cancel_method
            .receive_block(&mut h.ctx, &cancel_blk)
            .unwrap_err()
            .is_vm_error(VmError::StakeAlreadyRevoked));
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateStakeRewardsCappedAtMaxRewardEpochsPerCall`.
    #[test]
    fn update_stake_rewards_capped_at_max_reward_epochs_per_call() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 5;
        let mut h = new_stake_harness(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_stake_entry(&mut h, 0);

        update_stake_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            MAX_REWARD_EPOCHS_PER_CALL as i64
        );

        update_stake_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );

        // Third call: no-op.
        update_stake_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateStakeRewardsCapDoesNotSkipEpoch`.
    #[test]
    fn update_stake_rewards_cap_does_not_skip_epoch() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL;
        let mut h = new_stake_harness(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_stake_entry(&mut h, 0);

        update_stake_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );

        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        for epoch in 1..=epochs_to_make_due as u64 {
            let hist =
                definition::get_reward_deposit_history(&h.ctx.storage(), epoch, &addr).unwrap();
            assert!(hist.qsr.is_positive());
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateStakeRewardsUncappedBeforeSpork`.
    #[test]
    fn update_stake_rewards_uncapped_before_spork() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 20;
        let mut h = new_stake_harness(epochs_to_make_due as i64 + 1 + 3600, false);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_stake_entry(&mut h, 0);

        update_stake_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );
    }

    #[test]
    fn zero_weight_epoch_deletes_revoked_stake_only_post_spork() {
        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let id = Hash::new(b"revoked-zero-weight");

        // Pre-spork: entry with revoke_time before epoch start (weight 0) survives.
        let mut h_pre = new_stake_harness(5000, false);
        StakeInfo {
            stake_address: addr,
            amount: I512::ZERO,
            weighted_amount: I512::from_u64(100),
            start_time: 0,
            revoke_time: 1,
            expiration_time: 1,
            id,
        }
        .save(&mut h_pre.ctx.storage_mut())
        .unwrap();
        compute_stake_rewards_for_epoch(&mut h_pre.ctx, 2).unwrap();
        assert!(definition::get_stake_info(&h_pre.ctx.storage(), id, addr).is_ok());

        // Post-spork: deleted during zero-weight epoch settlement.
        let mut h_post = new_stake_harness(5000, true);
        StakeInfo {
            stake_address: addr,
            amount: I512::ZERO,
            weighted_amount: I512::from_u64(100),
            start_time: 0,
            revoke_time: 1,
            expiration_time: 1,
            id,
        }
        .save(&mut h_post.ctx.storage_mut())
        .unwrap();
        compute_stake_rewards_for_epoch(&mut h_post.ctx, 2).unwrap();
        assert!(matches!(
            definition::get_stake_info(&h_post.ctx.storage(), id, addr),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));
    }

    #[test]
    fn stake_u512_weighted_amount_and_u768_reward_precision() {
        // 257-bit weighted stake amount: 21 * (2^256 - 1) / 10 exceeds U256 without overflowing I512.
        let max_u256 = I512::from_uint(U256::MAX.widen::<8>());
        let weighted = get_weighted_stake_amount(max_u256, 12, 1).unwrap();
        assert!(weighted.mag.try_narrow::<4>().is_none());

        // Extreme U768 reward distribution: weighted stake near 2^256 * duration distributes
        // full epoch reward cleanly without overflowing U512 intermediates.
        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let id = Hash::new(b"extreme-u768");
        let mut h = new_stake_harness(5000, true);
        StakeInfo {
            stake_address: addr,
            amount: max_u256,
            weighted_amount: max_u256,
            start_time: 0,
            revoke_time: 0,
            expiration_time: 100_000,
            id,
        }
        .save(&mut h.ctx.storage_mut())
        .unwrap();
        compute_stake_rewards_for_epoch(&mut h.ctx, 1).unwrap();
        let hist = definition::get_reward_deposit_history(&h.ctx.storage(), 1, &addr).unwrap();
        assert_eq!(
            hist.qsr,
            I512::from_uint(stake_qsr_reward_per_epoch(1).widen::<8>())
        );
    }
}
