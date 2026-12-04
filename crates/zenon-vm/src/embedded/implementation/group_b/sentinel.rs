//! Sentinel embedded-contract implementation (`Register`, `Revoke`, `Update`).
//!
//! 1:1 port of Go `vm/embedded/implementation/sentinel.go`, including Bend fault-injection hook
//! `rewards-revoked-earns` strictly gated behind `#[cfg(feature = "bend-faults")]`.

use zenon_abi::constants::{
    sentinel_reward_for_epoch, PlasmaTable, VmError, SENTINEL_QSR_DEPOSIT_AMOUNT,
    SENTINEL_ZNN_REGISTER_AMOUNT,
};
use zenon_abi::definition::{self, RewardDeposit, SentinelInfo, ABI_SENTINEL};
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U256, U512};
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Address, QSR_TOKEN_STANDARD, SENTINEL_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_common::{zdebug, zerror};
use zenon_nom::{AccountBlock, Momentum as NomMomentum, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::implementation::common::{
    add_reward, check_and_consume_qsr, check_and_perform_update, check_and_perform_update_epoch,
};
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

/// Returns `(true, time_while_can_revoke)` if a sentinel registered at `registration_time` can
/// currently be revoked at momentum `m`, or `(false, time_until_can_revoke)` otherwise
/// (`implementation.GetSentinelRevokeStatus`).
pub fn get_sentinel_revoke_status(
    registration_time: i64,
    m: &NomMomentum,
    params: &ProtocolParams,
) -> (bool, i64) {
    let lock = i128::from(params.sentinel_lock_time_window);
    let revoke = i128::from(params.sentinel_revoke_time_window);
    let window = lock + revoke;
    if window <= 0 {
        return (false, 0);
    }
    let now = i128::from(system_time_to_unix_secs(m.timestamp_time()));
    let epoch_time = (now - i128::from(registration_time)) % window;
    if epoch_time < lock {
        (
            false,
            (lock - epoch_time).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
        )
    } else {
        (
            true,
            (window - epoch_time).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
        )
    }
}

/// `Register` embedded method (`implementation.RegisterSentinelMethod`): locks ZNN and consumes
/// deposited QSR to register a sentinel owned by the sender.
#[derive(Debug, Clone, Copy)]
pub struct RegisterSentinelMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for RegisterSentinelMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_SENTINEL
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.token_standard != ZNN_TOKEN_STANDARD
            || block.amount != WireInt::from_u256(SENTINEL_ZNN_REGISTER_AMOUNT)
        {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_SENTINEL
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
            zdebug!(target: targets::EMBEDDED, &format!("invalid register - syntactic validation failed: contract=sentinel address={} reason={}", send_block.address, err));
            return Err(err);
        }

        let existing = definition::get_sentinel_info_by_owner(&ctx.storage(), send_block.address)
            .map_err(ExecError::from_dwe_def)?;
        if existing.is_some() {
            zdebug!(target: targets::EMBEDDED, &format!("invalid register - existing address: contract=sentinel address={}", send_block.address));
            return Err(VmError::AlreadyRegistered.into());
        }

        let required_qsr = I512::from_uint(SENTINEL_QSR_DEPOSIT_AMOUNT.widen::<8>());
        if let Err(err) = check_and_consume_qsr(ctx, send_block.address, required_qsr) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid register - not enough deposited qsr: contract=sentinel address={}", send_block.address));
            return Err(err);
        }

        let frontier_momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

        let sentinel = SentinelInfo {
            owner: send_block.address,
            registration_timestamp: system_time_to_unix_secs(frontier_momentum.timestamp_time()),
            revoke_timestamp: 0,
            znn_amount: I512::from_uint(SENTINEL_ZNN_REGISTER_AMOUNT.widen::<8>()),
            qsr_amount: required_qsr,
        };
        sentinel
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("successfully register: contract=sentinel owner={} registration_timestamp={}", sentinel.owner, sentinel.registration_timestamp));
        Ok(Vec::new())
    }
}

/// `Revoke` embedded method (`implementation.RevokeSentinelMethod`): permanently revokes the
/// sender's sentinel during its periodic revoke window and refunds its locked ZNN and QSR.
#[derive(Debug, Clone, Copy)]
pub struct RevokeSentinelMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for RevokeSentinelMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_double_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_SENTINEL
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_SENTINEL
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
            zdebug!(target: targets::EMBEDDED, &format!("invalid revoke - syntactic validation failed: contract=sentinel address={} reason={}", send_block.address, err));
            return Err(err);
        }

        let frontier_momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

        let Some(mut sentinel) =
            definition::get_sentinel_info_by_owner(&ctx.storage(), send_block.address)
                .map_err(ExecError::from_dwe_def)?
        else {
            zdebug!(target: targets::EMBEDDED, &format!("invalid revoke - sentinel is not registered: contract=sentinel address={}", send_block.address));
            return Err(VmError::DataNonExistent.into());
        };

        if sentinel.revoke_timestamp != 0 {
            zdebug!(target: targets::EMBEDDED, &format!("invalid revoke - sentinel is already revoked: contract=sentinel address={}", send_block.address));
            return Err(VmError::AlreadyRevoked.into());
        }

        let (can_revoke, until_revoke) = get_sentinel_revoke_status(
            sentinel.registration_timestamp,
            &frontier_momentum,
            ctx.params(),
        );
        if !can_revoke {
            zdebug!(target: targets::EMBEDDED, &format!("invalid revoke - cannot be revoked yet: contract=sentinel address={} until_revoke={}", send_block.address, until_revoke));
            return Err(VmError::RevokeNotDue.into());
        }

        let znn_amount = sentinel.znn_amount;
        let qsr_amount = sentinel.qsr_amount;

        sentinel.revoke_timestamp = system_time_to_unix_secs(frontier_momentum.timestamp_time());
        sentinel.znn_amount = I512::ZERO;
        sentinel.qsr_amount = I512::ZERO;
        sentinel
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        zdebug!(target: targets::EMBEDDED, &format!("successfully revoke: contract=sentinel owner={} revoke_timestamp={}", sentinel.owner, sentinel.revoke_timestamp));

        Ok(vec![
            AccountBlock {
                address: SENTINEL_CONTRACT,
                to_address: sentinel.owner,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: WireInt::from_i512(znn_amount),
                token_standard: ZNN_TOKEN_STANDARD,
                data: Vec::new(),
                ..Default::default()
            },
            AccountBlock {
                address: SENTINEL_CONTRACT,
                to_address: sentinel.owner,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: WireInt::from_i512(qsr_amount),
                token_standard: QSR_TOKEN_STANDARD,
                data: Vec::new(),
                ..Default::default()
            },
        ])
    }
}

/// `Update` embedded method (`implementation.UpdateEmbeddedSentinelMethod`): settles due sentinel
/// reward epochs.
#[derive(Debug, Clone, Copy)]
pub struct UpdateEmbeddedSentinelMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdateEmbeddedSentinelMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_SENTINEL
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_SENTINEL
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
            zdebug!(target: targets::EMBEDDED, &format!("invalid update - syntactic validation failed: contract=sentinel address={} reason={}", send_block.address, err));
            return Err(err);
        }

        if let Err(err) = check_and_perform_update(ctx) {
            zdebug!(target: targets::EMBEDDED, &format!("invalid update - cannot perform update: contract=sentinel address={} reason={}", send_block.address, err));
            return Err(err);
        }

        update_sentinel_rewards(ctx)?;
        Ok(Vec::new())
    }
}

/// Returns `1` iff the sentinel has strictly greater than 90% active uptime during
/// `[start_time, end_time]`, and `0` otherwise (`implementation.getWeightedSentinel`).
pub(crate) fn get_weighted_sentinel(info: &SentinelInfo, start_time: i64, end_time: i64) -> U256 {
    let epoch_duration = i128::from(end_time) - i128::from(start_time);
    let start = start_time.max(info.registration_timestamp);
    let end = if info.revoke_timestamp != 0
        && !bend_faults::is_fault_armed(bend_faults::REWARDS_REVOKED_EARNS)
    {
        end_time.min(info.revoke_timestamp)
    } else {
        end_time
    };

    if start >= end {
        return U256::ZERO;
    }
    if epoch_duration * 90 < (i128::from(end) - i128::from(start)) * 100 {
        U256::ONE
    } else {
        U256::ZERO
    }
}

pub(crate) fn compute_sentinel_rewards_for_epoch(
    ctx: &mut EmbeddedVmCtx<'_>,
    epoch: u64,
) -> ExecResult<()> {
    let (start_t, end_t) = ctx.epoch_ticker().to_time(epoch);
    let start_unix = system_time_to_unix_secs(start_t);
    let end_unix = system_time_to_unix_secs(end_t);

    let (total_znn_amount, total_qsr_amount) = sentinel_reward_for_epoch(epoch);
    let mut cumulated_sentinel = U256::ZERO;
    let mut eligible: Vec<(Address, U256)> = Vec::new();
    let mut overflow = false;

    definition::iterate_sentinel_entries(&ctx.storage(), |sentinel_info| {
        let weight = get_weighted_sentinel(&sentinel_info, start_unix, end_unix);
        if !weight.is_zero() {
            match cumulated_sentinel.checked_add(weight) {
                Some(sum) => cumulated_sentinel = sum,
                None => overflow = true,
            }
            eligible.push((sentinel_info.owner, weight));
        }
        Ok(())
    })
    .map_err(ExecError::from_dwe_def)?;

    if overflow {
        return Err(ExecError::vm_panic("cumulated sentinel weight overflow"));
    }

    zdebug!(target: targets::EMBEDDED, &format!("updating sentinel reward: contract=sentinel epoch={} total_znn_reward={} total_qsr_reward={} cumulated_sentinel={} start_time={} end_time={}", epoch, total_znn_amount, total_qsr_amount, cumulated_sentinel, start_unix, end_unix));

    if cumulated_sentinel.is_zero() {
        return Ok(());
    }

    let denom: U512 = cumulated_sentinel.widen::<8>();
    for (owner, weight) in eligible {
        let (znn_q, _) = total_znn_amount
            .widening_mul_into::<4, 8>(weight)
            .checked_div_rem(denom)
            .ok_or_else(|| ExecError::vm_panic("zero cumulated sentinel weight"))?;
        let (qsr_q, _) = total_qsr_amount
            .widening_mul_into::<4, 8>(weight)
            .checked_div_rem(denom)
            .ok_or_else(|| ExecError::vm_panic("zero cumulated sentinel weight"))?;
        let znn_reward = I512::from_uint(znn_q);
        let qsr_reward = I512::from_uint(qsr_q);

        zdebug!(target: targets::EMBEDDED, &format!("giving rewards: contract=sentinel address={} epoch={} znn_amount={} qsr_amount={}", owner, epoch, znn_reward, qsr_reward));
        add_reward(
            ctx,
            epoch,
            &RewardDeposit {
                address: owner,
                znn: znn_reward,
                qsr: qsr_reward,
            },
        )?;
    }

    Ok(())
}

pub(crate) fn update_sentinel_rewards(ctx: &mut EmbeddedVmCtx<'_>) -> ExecResult<()> {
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
                zdebug!(target: targets::EMBEDDED, &format!("invalid update - rewards not due yet: contract=sentinel epoch={}", last_epoch.last_epoch.saturating_add(1)));
                return Ok(());
            }
            Err(err) => {
                zerror!(target: targets::EMBEDDED, &format!("unknown panic: contract=sentinel reason={}", err));
                return Err(err);
            }
        }
        compute_sentinel_rewards_for_epoch(ctx, last_epoch.last_epoch as u64)?;
    }
    if max_epochs != i32::MAX as usize {
        zdebug!(target: targets::EMBEDDED, &format!("reward update capped by MaxRewardEpochsPerCall: contract=sentinel last_settled={}", last_epoch.last_epoch));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zenon_abi::constants::{ALPHANET_PLASMA_TABLE, MAX_REWARD_EPOCHS_PER_CALL};
    use zenon_abi::definition::{
        LastEpochUpdate, QsrDeposit, REGISTER_SENTINEL_METHOD_NAME, REVOKE_SENTINEL_METHOD_NAME,
    };

    use crate::embedded::implementation::group_b::test_helpers::GroupBTestHarness;
    use crate::embedded::SporkFlags;

    use super::*;

    fn new_sentinel_harness(timestamp_unix: i64, dp_enforced: bool) -> GroupBTestHarness {
        let mut flags = SporkFlags::HTLC;
        if dp_enforced {
            flags |= SporkFlags::DYNAMIC_PLASMA;
        }
        GroupBTestHarness::new(SENTINEL_CONTRACT, timestamp_unix, 10, SporkFlags(flags))
    }

    fn seed_sentinel_entry(h: &mut GroupBTestHarness, registration_time: i64) {
        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let entry = SentinelInfo {
            owner: addr,
            registration_timestamp: registration_time,
            revoke_timestamp: 0,
            znn_amount: I512::from_u64(100),
            qsr_amount: I512::from_u64(100),
        };
        entry.save(&mut h.ctx.storage_mut()).unwrap();
    }

    #[test]
    fn sentinel_strict_gt_90_percent_uptime_and_revocation() {
        let owner = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        // Exact 90% uptime (90 out of 100s) MUST yield 0; 91 out of 100s yields 1.
        let s90 = SentinelInfo {
            owner,
            registration_timestamp: 10,
            revoke_timestamp: 0,
            znn_amount: I512::ONE,
            qsr_amount: I512::ONE,
        };
        assert_eq!(get_weighted_sentinel(&s90, 0, 100), U256::ZERO);

        let s91 = SentinelInfo {
            registration_timestamp: 9,
            ..s90.clone()
        };
        assert_eq!(get_weighted_sentinel(&s91, 0, 100), U256::ONE);

        // Revoked before epoch starts -> 0.
        let s_revoked = SentinelInfo {
            registration_timestamp: 0,
            revoke_timestamp: 50,
            ..s90
        };
        assert_eq!(get_weighted_sentinel(&s_revoked, 50, 150), U256::ZERO);
        assert_eq!(get_weighted_sentinel(&s_revoked, 100, 200), U256::ZERO);
    }

    #[test]
    fn sentinel_register_and_revoke_lifecycle() {
        let reg = RegisterSentinelMethod {
            method_name: REGISTER_SENTINEL_METHOD_NAME,
        };
        let rev = RevokeSentinelMethod {
            method_name: REVOKE_SENTINEL_METHOD_NAME,
        };
        assert_eq!(
            reg.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_simple
        );
        assert_eq!(
            rev.get_plasma(&ALPHANET_PLASMA_TABLE).unwrap(),
            ALPHANET_PLASMA_TABLE.embedded_w_double_withdraw
        );

        let owner = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let mut h = new_sentinel_harness(1_000, true);
        let lock = h.ctx.params().sentinel_lock_time_window;

        let reg_blk = AccountBlock {
            address: owner,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u256(SENTINEL_ZNN_REGISTER_AMOUNT),
            data: ABI_SENTINEL.pack_method_panic(REGISTER_SENTINEL_METHOD_NAME, &[]),
            ..Default::default()
        };
        // Fails without deposited QSR.
        assert!(reg
            .receive_block(&mut h.ctx, &reg_blk)
            .unwrap_err()
            .is_vm_error(VmError::NotEnoughDepositedQsr));

        // Deposit required QSR and register.
        QsrDeposit {
            address: owner,
            qsr: I512::from_uint(SENTINEL_QSR_DEPOSIT_AMOUNT.widen::<8>()),
        }
        .save(&mut h.ctx.storage_mut())
        .unwrap();
        assert!(reg.receive_block(&mut h.ctx, &reg_blk).unwrap().is_empty());

        // Second register rejected with AlreadyRegistered.
        assert!(reg
            .receive_block(&mut h.ctx, &reg_blk)
            .unwrap_err()
            .is_vm_error(VmError::AlreadyRegistered));

        // Early revoke fails with RevokeNotDue.
        let rev_blk = AccountBlock {
            address: owner,
            amount: WireInt::ZERO,
            data: ABI_SENTINEL.pack_method_panic(REVOKE_SENTINEL_METHOD_NAME, &[]),
            ..Default::default()
        };
        h.set_time(1_000 + lock - 1);
        assert!(rev
            .receive_block(&mut h.ctx, &rev_blk)
            .unwrap_err()
            .is_vm_error(VmError::RevokeNotDue));

        // Inside revoke window succeeds and emits ZNN + QSR refund blocks.
        h.set_time(1_000 + lock);
        let refunds = rev.receive_block(&mut h.ctx, &rev_blk).unwrap();
        assert_eq!(refunds.len(), 2);
        assert_eq!(refunds[0].token_standard, ZNN_TOKEN_STANDARD);
        assert_eq!(
            refunds[0].amount,
            WireInt::from_u256(SENTINEL_ZNN_REGISTER_AMOUNT)
        );
        assert_eq!(refunds[1].token_standard, QSR_TOKEN_STANDARD);
        assert_eq!(
            refunds[1].amount,
            WireInt::from_u256(SENTINEL_QSR_DEPOSIT_AMOUNT)
        );

        // Second revoke fails with AlreadyRevoked; re-register fails with AlreadyRegistered.
        assert!(rev
            .receive_block(&mut h.ctx, &rev_blk)
            .unwrap_err()
            .is_vm_error(VmError::AlreadyRevoked));
        assert!(reg
            .receive_block(&mut h.ctx, &reg_blk)
            .unwrap_err()
            .is_vm_error(VmError::AlreadyRegistered));
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateSentinelRewardsCappedAtMaxRewardEpochsPerCall`.
    #[test]
    fn update_sentinel_rewards_capped_at_max_reward_epochs_per_call() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 5;
        let mut h = new_sentinel_harness(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_sentinel_entry(&mut h, 0);

        update_sentinel_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            MAX_REWARD_EPOCHS_PER_CALL as i64
        );

        update_sentinel_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );

        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let mut history_before = HashMap::new();
        for epoch in 1..=epochs_to_make_due as u64 {
            let hist =
                definition::get_reward_deposit_history(&h.ctx.storage(), epoch, &addr).unwrap();
            assert!(hist.znn.is_positive());
            assert!(hist.qsr.is_positive());
            history_before.insert(epoch, hist);
        }

        // Third call: no-op, no duplicate credits.
        update_sentinel_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );
        for epoch in 1..=epochs_to_make_due as u64 {
            let hist =
                definition::get_reward_deposit_history(&h.ctx.storage(), epoch, &addr).unwrap();
            assert_eq!(hist.znn, history_before[&epoch].znn);
            assert_eq!(hist.qsr, history_before[&epoch].qsr);
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateSentinelRewardsCapDoesNotSkipEpoch`.
    #[test]
    fn update_sentinel_rewards_cap_does_not_skip_epoch() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL;
        let mut h = new_sentinel_harness(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_sentinel_entry(&mut h, 0);

        update_sentinel_rewards(&mut h.ctx).unwrap();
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
            assert!(hist.znn.is_positive());
            assert!(hist.qsr.is_positive());
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateSentinelRewardsUncappedBeforeSpork`.
    #[test]
    fn update_sentinel_rewards_uncapped_before_spork() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 20;
        let mut h = new_sentinel_harness(epochs_to_make_due as i64 + 1 + 3600, false);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_sentinel_entry(&mut h, 0);

        update_sentinel_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );
    }
}
