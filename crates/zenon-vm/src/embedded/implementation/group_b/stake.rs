//! Stake embedded-contract implementation (`Stake`, `Cancel`, `Update`).
//!
//! 1:1 port of Go `vm/embedded/implementation/stake.go`, including Bend fault-injection hooks
//! `stake-cancel-keeps-amount` and `stake-cancel-twice-after-spork` strictly gated behind
//! `#[cfg(feature = "bend-faults")]`.

use num_bigint::{BigInt, Sign};
use num_integer::Integer;
use num_traits::Zero;
use zenon_abi::constants::{stake_qsr_reward_per_epoch, PlasmaTable, VmError, STAKE_MIN_AMOUNT};
use zenon_abi::definition::{self, DefinitionError, RewardDeposit, StakeInfo, ABI_STAKE};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Hash, STAKE_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::implementation::common::{
    add_reward, check_and_perform_update, check_and_perform_update_epoch,
};
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

/// Computes the duration-weighted stake amount (`(9 + staking_time / stake_time_unit_sec) * amount / 10`).
pub fn get_weighted_stake_amount(
    amount: &BigInt,
    staking_time: i64,
    stake_time_unit_sec: i64,
) -> BigInt {
    if stake_time_unit_sec == 0 {
        return BigInt::ZERO;
    }
    let units = i128::from(staking_time) / i128::from(stake_time_unit_sec);
    let weighted = BigInt::from(9i128 + units) * amount;
    weighted.div_floor(&BigInt::from(10))
}

/// `Stake` embedded method (`implementation.StakeMethod`): locks ZNN for a chosen duration in
/// exchange for a weighted share of epoch QSR rewards.
#[derive(Debug, Clone, Copy)]
pub struct StakeMethod {
    pub method_name: &'static str,
}

impl StakeMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<i64> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        params: &ProtocolParams,
    ) -> VmResult<()> {
        let stake_time = self.unpack(&block.data)?;

        if block.amount < *STAKE_MIN_AMOUNT || block.token_standard != ZNN_TOKEN_STANDARD {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        if stake_time < params.stake_time_min_sec
            || stake_time > params.stake_time_max_sec
            || params.stake_time_unit_sec <= 0
            || stake_time % params.stake_time_unit_sec != 0
        {
            return Err(VmError::InvalidStakingPeriod.into());
        }

        block.data = ABI_STAKE.pack_method(self.method_name, &[stake_time.into()])?;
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
        let start_time = system_time_to_unix_secs(momentum.timestamp_time());

        let stake_info = StakeInfo {
            amount: send_block.amount.clone(),
            weighted_amount: get_weighted_stake_amount(
                &send_block.amount,
                stake_time,
                context.params().stake_time_unit_sec,
            ),
            start_time,
            revoke_time: 0,
            expiration_time: start_time.saturating_add(stake_time),
            stake_address: send_block.address,
            id: send_block.hash,
        };

        deal_with_err(stake_info.save(&*context.storage()));
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "stake",
            id = %stake_info.id,
            owner = %stake_info.stake_address,
            amount = %stake_info.amount,
            weighted_amount = %stake_info.weighted_amount,
            duration_in_days = stake_time / 24 / 60 / 60,
            "created stake entry"
        );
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
    fn unpack(&self, data: &[u8]) -> VmResult<Hash> {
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

        block.data = ABI_STAKE.pack_method(self.method_name, &[id.into()])?;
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
        let mut stake_info = match definition::get_stake_info(&*storage, id, send_block.address) {
            Ok(info) => info,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        if stake_info.revoke_time != 0
            && context.is_dynamic_plasma_spork_enforced()
            && !bend_faults::is_fault_armed(bend_faults::STAKE_CANCEL_TWICE_AFTER_SPORK)
        {
            return Err(VmError::StakeAlreadyRevoked.into());
        }

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let now = system_time_to_unix_secs(momentum.timestamp_time());

        if stake_info.expiration_time > now {
            return Err(VmError::RevokeNotDue.into());
        }

        let amount = stake_info.amount.clone();
        stake_info.revoke_time = now;
        // Signal that the amount has been received, to future-proof.
        if !bend_faults::is_fault_armed(bend_faults::STAKE_CANCEL_KEEPS_AMOUNT) {
            stake_info.amount = BigInt::ZERO;
        }
        deal_with_err(stake_info.save(&*storage));

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "stake",
            id = %stake_info.id,
            owner = %stake_info.stake_address,
            start_time = stake_info.start_time,
            revoke_time = stake_info.revoke_time,
            "revoked stake entry"
        );

        Ok(vec![AccountBlock {
            address: STAKE_CONTRACT,
            to_address: stake_info.stake_address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount,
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_STAKE
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_STAKE.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        check_and_perform_update(context)?;
        update_stake_rewards(context)?;
        Ok(Vec::new())
    }
}

/// Weighted stake amount accumulated over `[start_time, end_time]`.
pub(crate) fn get_weighted_stake(info: &StakeInfo, start_time: i64, end_time: i64) -> BigInt {
    let start = start_time.max(info.start_time);
    let end = if info.revoke_time != 0 {
        end_time.min(info.revoke_time)
    } else {
        end_time
    };

    if start >= end {
        return BigInt::ZERO;
    }
    BigInt::from(i128::from(end) - i128::from(start)) * &info.weighted_amount
}

pub(crate) fn compute_stake_rewards_for_epoch(
    context: &dyn AccountVmContext,
    epoch: u64,
) -> VmResult<()> {
    let (start_t, end_t) = context.epoch_ticker().to_time(epoch);
    let start_unix = system_time_to_unix_secs(start_t);
    let end_unix = system_time_to_unix_secs(end_t);

    let storage = context.storage();
    let mut cumulated_stake = BigInt::ZERO;
    let total_amount = stake_qsr_reward_per_epoch(epoch);

    definition::iterate_stake_entries(&*storage, |stake_info| {
        cumulated_stake += get_weighted_stake(&stake_info, start_unix, end_unix);
        Ok(())
    })?;

    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "stake",
        epoch,
        total_reward = %total_amount,
        cumulated_stake = %cumulated_stake,
        start_time = start_unix,
        end_time = end_unix,
        "updating stake reward"
    );

    if cumulated_stake.is_zero() {
        // Nothing to distribute, but from DynamicPlasmaSpork entries revoked
        // before endTime still leave storage during this epoch's update.
        if context.is_dynamic_plasma_spork_enforced() {
            definition::iterate_stake_entries(&*storage, |stake_info| {
                if stake_info.revoke_time != 0 && stake_info.revoke_time < end_unix {
                    tracing::debug!(
                        target: targets::EMBEDDED,
                        contract = "stake",
                        id = %stake_info.id,
                        revoke_time = stake_info.revoke_time,
                        "deleted stake entry"
                    );
                    deal_with_err(stake_info.delete(&*storage));
                }
                Ok(())
            })?;
        }
        return Ok(());
    }

    definition::iterate_stake_entries(&*storage, |stake_info| {
        let weighted = get_weighted_stake(&stake_info, start_unix, end_unix);
        let reward = (&total_amount * weighted) / &cumulated_stake;

        add_reward(
            context,
            epoch,
            &RewardDeposit {
                address: stake_info.stake_address,
                znn: BigInt::ZERO,
                qsr: reward.clone(),
            },
        );

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "stake",
            address = %stake_info.stake_address,
            id = %stake_info.id,
            epoch,
            qsr_amount = %reward,
            "giving rewards"
        );

        if stake_info.revoke_time != 0 && stake_info.revoke_time < end_unix {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "stake",
                id = %stake_info.id,
                revoke_time = stake_info.revoke_time,
                "deleted stake entry"
            );
            deal_with_err(stake_info.delete(&*storage));
        }
        Ok(())
    })?;

    Ok(())
}

pub(crate) fn update_stake_rewards(context: &dyn AccountVmContext) -> VmResult<()> {
    let mut last_epoch = definition::get_last_epoch_update(&*context.storage())?;

    // The Dynamic Plasma spork gates the per-call epoch bound. Before the
    // spork the loop is unbounded for consensus compatibility with
    // historical state; after the spork at most MaxRewardEpochsPerCall
    // epochs settle per receive.
    let max_epochs: usize = if context.is_dynamic_plasma_spork_enforced() {
        context.params().max_reward_epochs_per_call
    } else {
        i32::MAX as usize
    };

    for _ in 0..max_epochs {
        match check_and_perform_update_epoch(context, &mut last_epoch) {
            Ok(()) => {}
            Err(err) if err.is_vm_error(VmError::EpochUpdateTooRecent) => {
                tracing::debug!(
                    target: targets::EMBEDDED,
                    contract = "stake",
                    epoch = last_epoch.last_epoch.saturating_add(1),
                    "invalid update - rewards not due yet"
                );
                return Ok(());
            }
            Err(err) => {
                tracing::error!(
                    target: targets::EMBEDDED,
                    contract = "stake",
                    reason = %err,
                    "unknown panic"
                );
                return Err(err);
            }
        }
        compute_stake_rewards_for_epoch(context, last_epoch.last_epoch as u64)?;
    }
    if max_epochs != i32::MAX as usize {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "stake",
            last_settled = last_epoch.last_epoch,
            "reward update capped by MaxRewardEpochsPerCall"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use zenon_abi::constants::{ALPHANET_PLASMA_TABLE, DECIMALS, MAX_REWARD_EPOCHS_PER_CALL};
    use zenon_abi::definition::{LastEpochUpdate, CANCEL_STAKE_METHOD_NAME, STAKE_METHOD_NAME};
    use zenon_chain::account::new_account_store;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        AccountHeader, Address, Hash, HashHeight, PillarDelegationDetail, ZenonTokenStandard,
        QSR_TOKEN_STANDARD,
    };
    use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
    use zenon_nom::Momentum as NomMomentum;

    use super::*;

    struct StakeTestContext {
        account: Arc<dyn Account>,
        momentum: NomMomentum,
        dp_enforced: bool,
        params: Arc<ProtocolParams>,
    }

    impl StakeTestContext {
        fn new(timestamp_unix: i64, dp_enforced: bool) -> Self {
            let m = NomMomentum {
                chain_identifier: 100,
                height: 10,
                timestamp_unix: timestamp_unix as u64,
                timestamp: Some(unix_secs_to_system_time(timestamp_unix)),
                ..Default::default()
            };
            Self {
                account: new_account_store(STAKE_CONTRACT, new_mem_db()),
                momentum: m,
                dp_enforced,
                params: Arc::new(ProtocolParams::alphanet()),
            }
        }

        fn set_time(&mut self, timestamp_unix: i64) {
            self.momentum.timestamp_unix = timestamp_unix as u64;
            self.momentum.timestamp = Some(unix_secs_to_system_time(timestamp_unix));
        }
    }

    impl Account for StakeTestContext {
        fn address(&self) -> Address {
            self.account.address()
        }
        fn identifier(&self) -> HashHeight {
            self.account.identifier()
        }
        fn frontier(&self) -> Result<Option<AccountBlock>, ChainError> {
            self.account.frontier()
        }
        fn by_hash(&self, hash: Hash) -> Result<Option<AccountBlock>, ChainError> {
            self.account.by_hash(hash)
        }
        fn by_height(&self, height: u64) -> Result<Option<AccountBlock>, ChainError> {
            self.account.by_height(height)
        }
        fn more_by_height(&self, height: u64, count: u64) -> Result<Vec<AccountBlock>, ChainError> {
            self.account.more_by_height(height, count)
        }
        fn get_balance(&self, ts: ZenonTokenStandard) -> Result<BigInt, ChainError> {
            self.account.get_balance(ts)
        }
        fn set_balance(&self, ts: ZenonTokenStandard, amount: &BigInt) -> Result<(), ChainError> {
            self.account.set_balance(ts, amount)
        }
        fn get_balance_map(&self) -> Result<HashMap<ZenonTokenStandard, BigInt>, ChainError> {
            self.account.get_balance_map()
        }
        fn storage(&self) -> Arc<dyn Db> {
            self.account.storage()
        }
        fn get_chain_plasma(&self) -> Result<BigInt, ChainError> {
            self.account.get_chain_plasma()
        }
        fn add_chain_plasma(&self, add: u64) -> Result<(), ChainError> {
            self.account.add_chain_plasma(add)
        }
        fn is_received(&self, hash: Hash) -> bool {
            self.account.is_received(hash)
        }
        fn mark_as_received(&self, hash: Hash) -> Result<(), ChainError> {
            self.account.mark_as_received(hash)
        }
        fn sequencer_front(
            &self,
            mailbox: &dyn AccountMailbox,
        ) -> Result<Option<AccountHeader>, ChainError> {
            self.account.sequencer_front(mailbox)
        }
        fn sequencer_pop_front(&self) {
            self.account.sequencer_pop_front()
        }
        fn snapshot(&self) -> Arc<dyn Account> {
            self.account.snapshot()
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            self.account.changes()
        }
        fn apply(&self, patch: &Patch) -> Result<(), ChainError> {
            self.account.apply(patch)
        }
    }

    impl PillarReader for StakeTestContext {
        fn get_pillar_weights(&self) -> Result<HashMap<String, BigInt>, ConsensusError> {
            Ok(HashMap::new())
        }
        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            Arc::new(new_ticker(
                unix_secs_to_system_time(0),
                Duration::from_secs(1),
            ))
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

    impl AccountVmContext for StakeTestContext {
        fn params(&self) -> &Arc<ProtocolParams> {
            &self.params
        }
        fn cache_store(&self) -> Option<Arc<dyn Cache>> {
            None
        }
        fn momentum_store(&self) -> Option<Arc<dyn Momentum>> {
            None
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(Some(self.momentum.clone()))
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.momentum.clone()
        }
        fn save(&mut self) {}
        fn reset(&mut self) {}
        fn done(&mut self) {}
        fn add_balance(&self, _: &ZenonTokenStandard, _: &BigInt) {}
        fn sub_balance(&self, _: &ZenonTokenStandard, _: &BigInt) {}
        fn is_accelerator_spork_enforced(&self) -> bool {
            true
        }
        fn is_htlc_spork_enforced(&self) -> bool {
            true
        }
        fn is_bridge_and_liquidity_spork_enforced(&self) -> bool {
            true
        }
        fn is_dynamic_plasma_spork_enforced(&self) -> bool {
            self.dp_enforced
        }
        fn is_ptlc_spork_enforced(&self) -> bool {
            false
        }
    }

    fn seed_stake_entry(ctx: &StakeTestContext, start_time: i64) {
        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let entry = StakeInfo {
            stake_address: addr,
            amount: BigInt::from(100),
            start_time,
            revoke_time: 0,
            expiration_time: start_time + 1_000_000,
            id: Hash::from_hex("0000000000000000000000000000000000000000000000000000000000000001")
                .unwrap(),
            weighted_amount: BigInt::from(100),
        };
        entry.save(&*ctx.storage()).unwrap();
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
            amount: BigInt::from(DECIMALS),
            data: ABI_STAKE.pack_method_panic(STAKE_METHOD_NAME, &[unit.into()]),
            ..Default::default()
        };
        assert!(stake_method
            .validate_send_block(&mut bad, &ProtocolParams::alphanet())
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));

        bad.token_standard = ZNN_TOKEN_STANDARD;
        bad.data = ABI_STAKE.pack_method_panic(STAKE_METHOD_NAME, &[(unit + 1).into()]);
        assert!(stake_method
            .validate_send_block(&mut bad, &ProtocolParams::alphanet())
            .unwrap_err()
            .is_vm_error(VmError::InvalidStakingPeriod));

        // Pre-spork: stake -> early cancel refused -> due cancel succeeds -> second cancel pays 0.
        let mut ctx = StakeTestContext::new(1_000, false);
        let stake_id = Hash::new(b"stake-1");
        let mut stake_blk = AccountBlock {
            address: staker,
            hash: stake_id,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: BigInt::from(5 * DECIMALS),
            data: ABI_STAKE.pack_method_panic(STAKE_METHOD_NAME, &[(2 * unit).into()]),
            ..Default::default()
        };
        assert!(stake_method
            .receive_block(&mut ctx, &mut stake_blk)
            .unwrap()
            .is_empty());

        let info = definition::get_stake_info(&*ctx.storage(), stake_id, staker).unwrap();
        // (9 + 2) * 5 ZNN / 10 = 5.5 ZNN
        assert_eq!(info.weighted_amount, BigInt::from(55 * DECIMALS / 10));

        let mut cancel_blk = AccountBlock {
            address: staker,
            amount: BigInt::ZERO,
            data: ABI_STAKE.pack_method_panic(CANCEL_STAKE_METHOD_NAME, &[stake_id.into()]),
            ..Default::default()
        };
        assert!(cancel_method
            .receive_block(&mut ctx, &mut cancel_blk)
            .unwrap_err()
            .is_vm_error(VmError::RevokeNotDue));

        ctx.set_time(1_000 + 2 * unit);
        let first = cancel_method
            .receive_block(&mut ctx, &mut cancel_blk)
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].amount, BigInt::from(5 * DECIMALS));

        // Pre-spork second cancel succeeds with amount 0.
        let second = cancel_method
            .receive_block(&mut ctx, &mut cancel_blk)
            .unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].amount, BigInt::ZERO);

        // Post-spork second cancel rejected with StakeAlreadyRevoked.
        ctx.dp_enforced = true;
        assert!(cancel_method
            .receive_block(&mut ctx, &mut cancel_blk)
            .unwrap_err()
            .is_vm_error(VmError::StakeAlreadyRevoked));
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateStakeRewardsCappedAtMaxRewardEpochsPerCall`.
    #[test]
    fn update_stake_rewards_capped_at_max_reward_epochs_per_call() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 5;
        let ctx = StakeTestContext::new(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_stake_entry(&ctx, 0);

        update_stake_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            MAX_REWARD_EPOCHS_PER_CALL as i64
        );

        update_stake_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );

        // Third call: no-op.
        update_stake_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateStakeRewardsCapDoesNotSkipEpoch`.
    #[test]
    fn update_stake_rewards_cap_does_not_skip_epoch() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL;
        let ctx = StakeTestContext::new(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_stake_entry(&ctx, 0);

        update_stake_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );

        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        for epoch in 1..=epochs_to_make_due as u64 {
            let hist =
                definition::get_reward_deposit_history(&*ctx.storage(), epoch, &addr).unwrap();
            assert_eq!(hist.qsr.sign(), Sign::Plus);
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateStakeRewardsUncappedBeforeSpork`.
    #[test]
    fn update_stake_rewards_uncapped_before_spork() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 20;
        let ctx = StakeTestContext::new(epochs_to_make_due as i64 + 1 + 3600, false);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_stake_entry(&ctx, 0);

        update_stake_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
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
        let ctx_pre = StakeTestContext::new(5000, false);
        StakeInfo {
            stake_address: addr,
            amount: BigInt::ZERO,
            weighted_amount: BigInt::from(100),
            start_time: 0,
            revoke_time: 1,
            expiration_time: 1,
            id,
        }
        .save(&*ctx_pre.storage())
        .unwrap();
        compute_stake_rewards_for_epoch(&ctx_pre, 2).unwrap();
        assert!(definition::get_stake_info(&*ctx_pre.storage(), id, addr).is_ok());

        // Post-spork: deleted during zero-weight epoch settlement.
        let ctx_post = StakeTestContext::new(5000, true);
        StakeInfo {
            stake_address: addr,
            amount: BigInt::ZERO,
            weighted_amount: BigInt::from(100),
            start_time: 0,
            revoke_time: 1,
            expiration_time: 1,
            id,
        }
        .save(&*ctx_post.storage())
        .unwrap();
        compute_stake_rewards_for_epoch(&ctx_post, 2).unwrap();
        assert!(matches!(
            definition::get_stake_info(&*ctx_post.storage(), id, addr),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));
    }
}
