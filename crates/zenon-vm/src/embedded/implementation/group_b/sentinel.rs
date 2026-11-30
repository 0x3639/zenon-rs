//! Sentinel embedded-contract implementation (`Register`, `Revoke`, `Update`).
//!
//! 1:1 port of Go `vm/embedded/implementation/sentinel.go`, including Bend fault-injection hook
//! `rewards-revoked-earns` strictly gated behind `#[cfg(feature = "bend-faults")]`.

use num_bigint::{BigInt, Sign};
use num_traits::Zero;
use zenon_abi::constants::{
    sentinel_reward_for_epoch, PlasmaTable, VmError, SENTINEL_QSR_DEPOSIT_AMOUNT,
    SENTINEL_ZNN_REGISTER_AMOUNT,
};
use zenon_abi::definition::{self, RewardDeposit, SentinelInfo, ABI_SENTINEL};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{QSR_TOKEN_STANDARD, SENTINEL_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_nom::{AccountBlock, Momentum as NomMomentum, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::implementation::common::{
    add_reward, check_and_consume_qsr, check_and_perform_update, check_and_perform_update_epoch,
};
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_SENTINEL
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.token_standard != ZNN_TOKEN_STANDARD
            || block.amount != *SENTINEL_ZNN_REGISTER_AMOUNT
        {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_SENTINEL.pack_method(self.method_name, &[])?;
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
                contract = "sentinel",
                address = %send_block.address,
                reason = %err,
                "invalid register - syntactic validation failed"
            );
            return Err(err);
        }

        let storage = context.storage();
        if definition::get_sentinel_info_by_owner(&*storage, send_block.address).is_some() {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "sentinel",
                address = %send_block.address,
                "invalid register - existing address"
            );
            return Err(VmError::AlreadyRegistered.into());
        }

        if let Err(err) =
            check_and_consume_qsr(context, send_block.address, &SENTINEL_QSR_DEPOSIT_AMOUNT)
        {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "sentinel",
                address = %send_block.address,
                "invalid register - not enough deposited qsr"
            );
            return Err(err);
        }

        let frontier_momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;

        let sentinel = SentinelInfo {
            owner: send_block.address,
            registration_timestamp: system_time_to_unix_secs(frontier_momentum.timestamp_time()),
            revoke_timestamp: 0,
            znn_amount: SENTINEL_ZNN_REGISTER_AMOUNT.clone(),
            qsr_amount: SENTINEL_QSR_DEPOSIT_AMOUNT.clone(),
        };
        sentinel.save(&*storage);
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "sentinel",
            owner = %sentinel.owner,
            registration_timestamp = sentinel.registration_timestamp,
            "successfully register"
        );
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_double_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_SENTINEL
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_SENTINEL.pack_method(self.method_name, &[])?;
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
                contract = "sentinel",
                address = %send_block.address,
                reason = %err,
                "invalid revoke - syntactic validation failed"
            );
            return Err(err);
        }

        let frontier_momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;

        let storage = context.storage();
        let Some(mut sentinel) =
            definition::get_sentinel_info_by_owner(&*storage, send_block.address)
        else {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "sentinel",
                address = %send_block.address,
                "invalid revoke - sentinel is not registered"
            );
            return Err(VmError::DataNonExistent.into());
        };

        if sentinel.revoke_timestamp != 0 {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "sentinel",
                address = %send_block.address,
                "invalid revoke - sentinel is already revoked"
            );
            return Err(VmError::AlreadyRevoked.into());
        }

        let (can_revoke, until_revoke) = get_sentinel_revoke_status(
            sentinel.registration_timestamp,
            &frontier_momentum,
            context.params(),
        );
        if !can_revoke {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "sentinel",
                address = %send_block.address,
                until_revoke,
                "invalid revoke - cannot be revoked yet"
            );
            return Err(VmError::RevokeNotDue.into());
        }

        let znn_amount = sentinel.znn_amount.clone();
        let qsr_amount = sentinel.qsr_amount.clone();

        sentinel.revoke_timestamp = system_time_to_unix_secs(frontier_momentum.timestamp_time());
        sentinel.znn_amount = BigInt::ZERO;
        sentinel.qsr_amount = BigInt::ZERO;
        sentinel.save(&*storage);

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "sentinel",
            owner = %sentinel.owner,
            revoke_timestamp = sentinel.revoke_timestamp,
            "successfully revoke"
        );

        Ok(vec![
            AccountBlock {
                address: SENTINEL_CONTRACT,
                to_address: sentinel.owner,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: znn_amount,
                token_standard: ZNN_TOKEN_STANDARD,
                data: Vec::new(),
                ..Default::default()
            },
            AccountBlock {
                address: SENTINEL_CONTRACT,
                to_address: sentinel.owner,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: qsr_amount,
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_SENTINEL
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_SENTINEL.pack_method(self.method_name, &[])?;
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
                contract = "sentinel",
                address = %send_block.address,
                reason = %err,
                "invalid update - syntactic validation failed"
            );
            return Err(err);
        }

        if let Err(err) = check_and_perform_update(context) {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "sentinel",
                address = %send_block.address,
                reason = %err,
                "invalid update - cannot perform update"
            );
            return Err(err);
        }

        update_sentinel_rewards(context)?;
        Ok(Vec::new())
    }
}

/// Returns `1` iff the sentinel has strictly greater than 90% active uptime during
/// `[start_time, end_time]`, and `0` otherwise (`implementation.getWeightedSentinel`).
pub(crate) fn get_weighted_sentinel(info: &SentinelInfo, start_time: i64, end_time: i64) -> BigInt {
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
        return BigInt::ZERO;
    }
    if epoch_duration * 90 < (i128::from(end) - i128::from(start)) * 100 {
        BigInt::from(1)
    } else {
        BigInt::ZERO
    }
}

pub(crate) fn compute_sentinel_rewards_for_epoch(
    context: &dyn AccountVmContext,
    epoch: u64,
) -> VmResult<()> {
    let (start_t, end_t) = context.epoch_ticker().to_time(epoch);
    let start_unix = system_time_to_unix_secs(start_t);
    let end_unix = system_time_to_unix_secs(end_t);

    let storage = context.storage();
    let mut cumulated_sentinel = BigInt::ZERO;
    let (total_znn_amount, total_qsr_amount) = sentinel_reward_for_epoch(epoch);

    definition::iterate_sentinel_entries(&*storage, |sentinel_info| {
        cumulated_sentinel += get_weighted_sentinel(&sentinel_info, start_unix, end_unix);
        Ok(())
    })?;

    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "sentinel",
        epoch,
        total_znn_reward = %total_znn_amount,
        total_qsr_reward = %total_qsr_amount,
        cumulated_sentinel = %cumulated_sentinel,
        start_time = start_unix,
        end_time = end_unix,
        "updating sentinel reward"
    );

    if cumulated_sentinel.is_zero() {
        return Ok(());
    }

    definition::iterate_sentinel_entries(&*storage, |sentinel_info| {
        let weight = get_weighted_sentinel(&sentinel_info, start_unix, end_unix);
        if weight.is_zero() {
            return Ok(());
        }

        let znn_reward = (&total_znn_amount * &weight) / &cumulated_sentinel;
        let qsr_reward = (&total_qsr_amount * &weight) / &cumulated_sentinel;

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "sentinel",
            address = %sentinel_info.owner,
            epoch,
            znn_amount = %znn_reward,
            qsr_amount = %qsr_reward,
            "giving rewards"
        );
        add_reward(
            context,
            epoch,
            &RewardDeposit {
                address: sentinel_info.owner,
                znn: znn_reward,
                qsr: qsr_reward,
            },
        );
        Ok(())
    })?;

    Ok(())
}

pub(crate) fn update_sentinel_rewards(context: &dyn AccountVmContext) -> VmResult<()> {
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
                    contract = "sentinel",
                    epoch = last_epoch.last_epoch.saturating_add(1),
                    "invalid update - rewards not due yet"
                );
                return Ok(());
            }
            Err(err) => {
                tracing::error!(
                    target: targets::EMBEDDED,
                    contract = "sentinel",
                    reason = %err,
                    "unknown panic"
                );
                return Err(err);
            }
        }
        compute_sentinel_rewards_for_epoch(context, last_epoch.last_epoch as u64)?;
    }
    if max_epochs != i32::MAX as usize {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "sentinel",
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

    use zenon_abi::constants::{ALPHANET_PLASMA_TABLE, MAX_REWARD_EPOCHS_PER_CALL};
    use zenon_abi::definition::{
        LastEpochUpdate, QsrDeposit, REGISTER_SENTINEL_METHOD_NAME, REVOKE_SENTINEL_METHOD_NAME,
    };
    use zenon_chain::account::new_account_store;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        AccountHeader, Address, Hash, HashHeight, PillarDelegationDetail, ZenonTokenStandard,
    };
    use zenon_consensus::{ConsensusError, EpochStats, PillarReader};

    use super::*;

    struct SentinelTestContext {
        account: Arc<dyn Account>,
        momentum: NomMomentum,
        dp_enforced: bool,
        params: Arc<ProtocolParams>,
    }

    impl SentinelTestContext {
        fn new(timestamp_unix: i64, dp_enforced: bool) -> Self {
            let m = NomMomentum {
                chain_identifier: 100,
                height: 10,
                timestamp_unix: timestamp_unix as u64,
                timestamp: Some(unix_secs_to_system_time(timestamp_unix)),
                ..Default::default()
            };
            Self {
                account: new_account_store(SENTINEL_CONTRACT, new_mem_db()),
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

    impl Account for SentinelTestContext {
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

    impl PillarReader for SentinelTestContext {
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

    impl AccountVmContext for SentinelTestContext {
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

    fn seed_sentinel_entry(ctx: &SentinelTestContext, registration_time: i64) {
        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let entry = SentinelInfo {
            owner: addr,
            registration_timestamp: registration_time,
            revoke_timestamp: 0,
            znn_amount: BigInt::from(100),
            qsr_amount: BigInt::from(100),
        };
        entry.save(&*ctx.storage());
    }

    #[test]
    fn sentinel_strict_gt_90_percent_uptime_and_revocation() {
        let owner = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        // Exact 90% uptime (90 out of 100s) MUST yield 0; 91 out of 100s yields 1.
        let s90 = SentinelInfo {
            owner,
            registration_timestamp: 10,
            revoke_timestamp: 0,
            znn_amount: BigInt::from(1),
            qsr_amount: BigInt::from(1),
        };
        assert_eq!(get_weighted_sentinel(&s90, 0, 100), BigInt::ZERO);

        let s91 = SentinelInfo {
            registration_timestamp: 9,
            ..s90.clone()
        };
        assert_eq!(get_weighted_sentinel(&s91, 0, 100), BigInt::from(1));

        // Revoked before epoch starts -> 0.
        let s_revoked = SentinelInfo {
            registration_timestamp: 0,
            revoke_timestamp: 50,
            ..s90
        };
        assert_eq!(get_weighted_sentinel(&s_revoked, 50, 150), BigInt::ZERO);
        assert_eq!(get_weighted_sentinel(&s_revoked, 100, 200), BigInt::ZERO);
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
        let mut ctx = SentinelTestContext::new(1_000, true);
        let lock = ctx.params.sentinel_lock_time_window;

        let mut reg_blk = AccountBlock {
            address: owner,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: SENTINEL_ZNN_REGISTER_AMOUNT.clone(),
            data: ABI_SENTINEL.pack_method_panic(REGISTER_SENTINEL_METHOD_NAME, &[]),
            ..Default::default()
        };
        // Fails without deposited QSR.
        assert!(reg
            .receive_block(&mut ctx, &mut reg_blk)
            .unwrap_err()
            .is_vm_error(VmError::NotEnoughDepositedQsr));

        // Deposit required QSR and register.
        QsrDeposit {
            address: owner,
            qsr: SENTINEL_QSR_DEPOSIT_AMOUNT.clone(),
        }
        .save(&*ctx.storage())
        .unwrap();
        assert!(reg
            .receive_block(&mut ctx, &mut reg_blk)
            .unwrap()
            .is_empty());

        // Second register rejected with AlreadyRegistered.
        assert!(reg
            .receive_block(&mut ctx, &mut reg_blk)
            .unwrap_err()
            .is_vm_error(VmError::AlreadyRegistered));

        // Early revoke fails with RevokeNotDue.
        let mut rev_blk = AccountBlock {
            address: owner,
            amount: BigInt::ZERO,
            data: ABI_SENTINEL.pack_method_panic(REVOKE_SENTINEL_METHOD_NAME, &[]),
            ..Default::default()
        };
        ctx.set_time(1_000 + lock - 1);
        assert!(rev
            .receive_block(&mut ctx, &mut rev_blk)
            .unwrap_err()
            .is_vm_error(VmError::RevokeNotDue));

        // Inside revoke window succeeds and emits ZNN + QSR refund blocks.
        ctx.set_time(1_000 + lock);
        let refunds = rev.receive_block(&mut ctx, &mut rev_blk).unwrap();
        assert_eq!(refunds.len(), 2);
        assert_eq!(refunds[0].token_standard, ZNN_TOKEN_STANDARD);
        assert_eq!(refunds[0].amount, *SENTINEL_ZNN_REGISTER_AMOUNT);
        assert_eq!(refunds[1].token_standard, QSR_TOKEN_STANDARD);
        assert_eq!(refunds[1].amount, *SENTINEL_QSR_DEPOSIT_AMOUNT);

        // Second revoke fails with AlreadyRevoked; re-register fails with AlreadyRegistered.
        assert!(rev
            .receive_block(&mut ctx, &mut rev_blk)
            .unwrap_err()
            .is_vm_error(VmError::AlreadyRevoked));
        assert!(reg
            .receive_block(&mut ctx, &mut reg_blk)
            .unwrap_err()
            .is_vm_error(VmError::AlreadyRegistered));
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateSentinelRewardsCappedAtMaxRewardEpochsPerCall`.
    #[test]
    fn update_sentinel_rewards_capped_at_max_reward_epochs_per_call() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 5;
        let ctx = SentinelTestContext::new(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_sentinel_entry(&ctx, 0);

        update_sentinel_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            MAX_REWARD_EPOCHS_PER_CALL as i64
        );

        update_sentinel_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );

        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        let mut history_before = HashMap::new();
        for epoch in 1..=epochs_to_make_due as u64 {
            let h = definition::get_reward_deposit_history(&*ctx.storage(), epoch, &addr).unwrap();
            assert_eq!(h.znn.sign(), Sign::Plus);
            assert_eq!(h.qsr.sign(), Sign::Plus);
            history_before.insert(epoch, h);
        }

        // Third call: no-op, no duplicate credits.
        update_sentinel_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );
        for epoch in 1..=epochs_to_make_due as u64 {
            let h = definition::get_reward_deposit_history(&*ctx.storage(), epoch, &addr).unwrap();
            assert_eq!(h.znn, history_before[&epoch].znn);
            assert_eq!(h.qsr, history_before[&epoch].qsr);
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateSentinelRewardsCapDoesNotSkipEpoch`.
    #[test]
    fn update_sentinel_rewards_cap_does_not_skip_epoch() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL;
        let ctx = SentinelTestContext::new(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_sentinel_entry(&ctx, 0);

        update_sentinel_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );

        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        for epoch in 1..=epochs_to_make_due as u64 {
            let h = definition::get_reward_deposit_history(&*ctx.storage(), epoch, &addr).unwrap();
            assert_eq!(h.znn.sign(), Sign::Plus);
            assert_eq!(h.qsr.sign(), Sign::Plus);
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdateSentinelRewardsUncappedBeforeSpork`.
    #[test]
    fn update_sentinel_rewards_uncapped_before_spork() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 20;
        let ctx = SentinelTestContext::new(epochs_to_make_due as i64 + 1 + 3600, false);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_sentinel_entry(&ctx, 0);

        update_sentinel_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );
    }
}
