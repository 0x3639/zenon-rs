//! Shared embedded-contract machinery (`vm/embedded/implementation/common.go`).
//!
//! 1:1 port of Go `vm/embedded/implementation/common.go`:
//! - Update throttle (`can_perform_update`, `check_and_perform_update`)
//! - Epoch ratchet (`can_perform_epoch_update`, `check_and_perform_update_epoch`) with
//!   `rewards-epoch-resettled` bend-fault hook
//! - Reward bookkeeping (`add_reward`, [`CollectRewardMethod`]) with little-endian
//!   `RewardDepositHistory` keys and `rewards-double-claim` bend-fault hook
//! - Registration QSR deposits (`check_and_consume_qsr`, [`DepositQsrMethod`],
//!   [`WithdrawQsrMethod`])
//! - Donations ([`DonateMethod`])
//! - Pillar voting ([`VoteByNameMethod`], [`VoteByProdAddressMethod`],
//!   `reject_expired_project_vote`)
//! - Bridge/Liquidity security & time challenges (`time_challenge`, `check_security_initialized`,
//!   `check_nominated_guardians`)

use std::collections::HashSet;

use num_bigint::{BigInt, Sign};
use num_traits::Zero;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{PlasmaTable, VmError};
use zenon_abi::definition::{
    self, DefinitionError, LastEpochUpdate, PillarVote, RewardDeposit, SecurityInfoVariable,
    TimeChallengeInfo, ABI_COMMON, ABI_TOKEN, MINT_METHOD_NAME, VOTE_NOT_VALID,
};
use zenon_abi::GoString;
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Address, Hash, QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

/// Checks whether the embedded contract can be updated (`common.CanPerformUpdate`).
///
/// Returns `Err(VmExecError::Vm(VmError::UpdateTooRecent))` when fewer than
/// `params.update_min_num_momentums` momentums have elapsed since the last update.
pub fn can_perform_update(context: &dyn AccountVmContext) -> VmResult<()> {
    let momentum = context
        .get_frontier_momentum()?
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
    let current_height = momentum.height;
    let last_update = definition::get_last_update(&*context.storage())?;

    if last_update
        .height
        .saturating_add(context.params().update_min_num_momentums)
        <= current_height
    {
        Ok(())
    } else {
        Err(VmError::UpdateTooRecent.into())
    }
}

/// Checks whether an update is due and records the frontier momentum height as the new
/// `LastUpdateVariable` (`common.checkAndPerformUpdate`).
pub fn check_and_perform_update(context: &dyn AccountVmContext) -> VmResult<()> {
    can_perform_update(context)?;

    let storage = context.storage();
    let mut last_update = definition::get_last_update(&*storage).unwrap_or_default();
    let momentum = context
        .get_frontier_momentum()?
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "common",
        address = %context.address(),
        current_height = momentum.height,
        last_update_height = last_update.height,
        "updating contract state"
    );

    last_update.height = momentum.height;
    deal_with_err(last_update.save(&*storage));
    Ok(())
}

/// Checks whether the embedded contract can settle the next reward epoch
/// (`common.CanPerformEpochUpdate`).
///
/// Returns `Err(VmExecError::Vm(VmError::EpochUpdateTooRecent))` when the frontier momentum's
/// timestamp is earlier than `current_epoch_end_time + params.reward_time_limit`.
pub fn can_perform_epoch_update(
    context: &dyn AccountVmContext,
    epoch: &LastEpochUpdate,
) -> VmResult<()> {
    let next_epoch = epoch
        .last_epoch
        .checked_add(1)
        .and_then(|e| u64::try_from(e).ok())
        .ok_or_else(|| VmExecError::Other("epoch counter out of range".into()))?;
    let (_, current_epoch_end_time) = context.epoch_ticker().to_time(next_epoch);
    let frontier_momentum = context
        .get_frontier_momentum()?
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;

    let frontier_unix = frontier_momentum
        .timestamp
        .map(system_time_to_unix_secs)
        .unwrap_or(frontier_momentum.timestamp_unix as i64);
    let end_unix = system_time_to_unix_secs(current_epoch_end_time);

    if frontier_unix < end_unix.saturating_add(context.params().reward_time_limit)
        && !(bend_faults::is_fault_armed(bend_faults::REWARDS_EPOCH_RESETTLED)
            && context.is_dynamic_plasma_spork_enforced())
    {
        return Err(VmError::EpochUpdateTooRecent.into());
    }
    Ok(())
}

/// Checks whether the next reward epoch is due, advances `epoch.last_epoch` by 1, and saves it
/// (`common.checkAndPerformUpdateEpoch`).
pub fn check_and_perform_update_epoch(
    context: &dyn AccountVmContext,
    epoch: &mut LastEpochUpdate,
) -> VmResult<()> {
    can_perform_epoch_update(context, epoch)?;
    epoch.last_epoch = epoch
        .last_epoch
        .checked_add(1)
        .ok_or_else(|| VmExecError::Other("epoch counter overflow".into()))?;
    epoch.save(&*context.storage())?;
    Ok(())
}

/// Credits `reward` to both the live `RewardDeposit` and the little-endian-keyed
/// `RewardDepositHistory` entry for `epoch` (`common.addReward`).
pub fn add_reward(context: &dyn AccountVmContext, epoch: u64, reward: &RewardDeposit) {
    let storage = context.storage();

    let mut deposit = deal_with_err(definition::get_reward_deposit(&*storage, &reward.address));
    deposit.znn += &reward.znn;
    deposit.qsr += &reward.qsr;
    deal_with_err(deposit.save(&*storage));

    let mut his_deposit = deal_with_err(definition::get_reward_deposit_history(
        &*storage,
        epoch,
        &reward.address,
    ));
    his_deposit.znn += &reward.znn;
    his_deposit.qsr += &reward.qsr;
    deal_with_err(his_deposit.save(&*storage));
}

/// Shared `CollectReward` embedded method (`common.CollectRewardMethod`).
#[derive(Debug, Clone, Copy)]
pub struct CollectRewardMethod {
    pub method_name: &'static str,
    pub plasma: u64,
}

impl EmbeddedMethod for CollectRewardMethod {
    fn get_plasma(&self, _plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(self.plasma)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_COMMON
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_COMMON.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let storage = context.storage();
        let deposit = deal_with_err(definition::get_reward_deposit(
            &*storage,
            &send_block.address,
        ));

        if deposit.znn.is_zero() && deposit.qsr.is_zero() {
            return Err(VmError::NothingToWithdraw.into());
        }

        let mut result = Vec::with_capacity(2);
        if deposit.znn.sign() == Sign::Plus {
            result.push(AccountBlock {
                address: send_block.to_address,
                to_address: TOKEN_CONTRACT,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: BigInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                data: ABI_TOKEN.pack_method_panic(
                    MINT_METHOD_NAME,
                    &[
                        ZNN_TOKEN_STANDARD.into(),
                        AbiValue::from(&deposit.znn),
                        send_block.address.into(),
                    ],
                ),
                ..Default::default()
            });
        }
        if deposit.qsr.sign() == Sign::Plus {
            // Exact Go parity (`common.go:202`): `TokenStandard` on the mint call is
            // `ZnnTokenStandard` even when minting QSR (amount is 0).
            result.push(AccountBlock {
                address: send_block.to_address,
                to_address: TOKEN_CONTRACT,
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: BigInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                data: ABI_TOKEN.pack_method_panic(
                    MINT_METHOD_NAME,
                    &[
                        QSR_TOKEN_STANDARD.into(),
                        AbiValue::from(&deposit.qsr),
                        send_block.address.into(),
                    ],
                ),
                ..Default::default()
            });
        }

        if !bend_faults::is_fault_armed(bend_faults::REWARDS_DOUBLE_CLAIM) {
            deal_with_err(deposit.delete(&*storage));
        }

        Ok(result)
    }
}

/// Checks that `owner_address` has at least `required_amount` QSR deposited and consumes it
/// (`common.checkAndConsumeQsr`).
pub fn check_and_consume_qsr(
    context: &dyn AccountVmContext,
    owner_address: Address,
    required_amount: &BigInt,
) -> VmResult<()> {
    let storage = context.storage();
    let mut qsr_deposit = deal_with_err(definition::get_qsr_deposit(&*storage, &owner_address));

    if &qsr_deposit.qsr < required_amount {
        return Err(VmError::NotEnoughDepositedQsr.into());
    }
    qsr_deposit.qsr -= required_amount;

    if qsr_deposit.qsr.is_zero() {
        deal_with_err(qsr_deposit.delete(&*storage));
    } else {
        deal_with_err(qsr_deposit.save(&*storage));
    }

    Ok(())
}

/// Shared `DepositQsr` embedded method (`common.DepositQsrMethod`).
#[derive(Debug, Clone, Copy)]
pub struct DepositQsrMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for DepositQsrMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_COMMON
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.token_standard != QSR_TOKEN_STANDARD || block.amount.sign() != Sign::Plus {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_COMMON.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let storage = context.storage();
        let mut qsr_deposit =
            deal_with_err(definition::get_qsr_deposit(&*storage, &send_block.address));
        qsr_deposit.qsr += &send_block.amount;
        deal_with_err(qsr_deposit.save(&*storage));
        Ok(Vec::new())
    }
}

/// Shared `WithdrawQsr` embedded method (`common.WithdrawQsrMethod`).
#[derive(Debug, Clone, Copy)]
pub struct WithdrawQsrMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for WithdrawQsrMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_COMMON
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_COMMON.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let storage = context.storage();
        let qsr_deposit =
            deal_with_err(definition::get_qsr_deposit(&*storage, &send_block.address));

        if qsr_deposit.qsr.is_zero() {
            return Err(VmError::NothingToWithdraw.into());
        }
        deal_with_err(qsr_deposit.delete(&*storage));

        Ok(vec![AccountBlock {
            address: send_block.to_address,
            to_address: qsr_deposit.address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: qsr_deposit.qsr,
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_COMMON
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::Plus {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_COMMON.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        tracing::info!(
            target: targets::EMBEDDED,
            contract = "common",
            embedded = %send_block.to_address,
            from_address = %send_block.address,
            zts = %send_block.token_standard,
            amount = %send_block.amount,
            "received donation"
        );
        Ok(Vec::new())
    }
}

/// Returns `Err(VmError::DataNonExistent)` when `id` belongs to a project whose voting window
/// (`params.accelerator_project_voting_period`) has elapsed (`common.rejectExpiredProjectVote`).
///
/// Callers must gate on `context.is_dynamic_plasma_spork_enforced()`.
pub fn reject_expired_project_vote(context: &dyn AccountVmContext, id: Hash) -> VmResult<()> {
    let Ok(project) = definition::get_project_entry(&*context.storage(), id) else {
        return Ok(());
    };
    let frontier_momentum = context
        .get_frontier_momentum()?
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
    let frontier_unix = frontier_momentum
        .timestamp
        .map(system_time_to_unix_secs)
        .unwrap_or(frontier_momentum.timestamp_unix as i64);
    if project
        .creation_timestamp
        .saturating_add(context.params().accelerator_project_voting_period)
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
    pub fn fee(&self) -> VmResult<BigInt> {
        Ok(BigInt::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> VmResult<PillarVote> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        if param.vote >= VOTE_NOT_VALID {
            return Err(VmError::ForbiddenParam.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_COMMON.pack_method(
            self.method_name,
            &[
                param.id.into(),
                AbiValue::from(&param.name),
                param.vote.into(),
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
        match definition::get_votable_hash(&*storage, param.id) {
            Ok(_) => {}
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err::<(), _>(err)),
        }

        if context.is_dynamic_plasma_spork_enforced() {
            reject_expired_project_vote(context, param.id)?;
        }

        let pillar_list = deal_with_err(
            context
                .momentum_store()
                .expect("account vm context has no momentum store")
                .get_active_pillars(),
        );

        let found = pillar_list
            .iter()
            .any(|p| p.name == param.name && p.stake_address == send_block.address);
        if !found {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "common",
                send_block_address = %send_block.address,
                "unable to find pillar"
            );
            return Err(VmError::ForbiddenParam.into());
        }

        param.save(&*storage);
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "common",
            id = %param.id,
            "voted for hash"
        );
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
    pub fn fee(&self) -> VmResult<BigInt> {
        Ok(BigInt::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> VmResult<(Hash, u8)> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let (id, vote) = self.unpack(&block.data)?;
        if vote >= VOTE_NOT_VALID {
            return Err(VmError::ForbiddenParam.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_COMMON.pack_method(self.method_name, &[id.into(), vote.into()])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let (id, vote) = self.unpack(&send_block.data)?;

        let storage = context.storage();
        match definition::get_votable_hash(&*storage, id) {
            Ok(_) => {}
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err::<(), _>(err)),
        }

        if context.is_dynamic_plasma_spork_enforced() {
            reject_expired_project_vote(context, id)?;
        }

        let pillar_list = deal_with_err(
            context
                .momentum_store()
                .expect("account vm context has no momentum store")
                .get_active_pillars(),
        );

        let mut pillar_name: Option<GoString> = None;
        for pillar in &pillar_list {
            if pillar.block_producing_address == send_block.address {
                pillar_name = Some(pillar.name.clone());
                break;
            }
        }
        let Some(name) = pillar_name else {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "common",
                send_block_address = %send_block.address,
                "unable to find pillar"
            );
            return Err(VmError::ForbiddenParam.into());
        };

        let param = PillarVote { id, name, vote };
        param.save(&*storage);
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "common",
            id = %param.id,
            "voted for hash"
        );
        Ok(Vec::new())
    }
}

/// Two-step time-challenge submission guard used by bridge and liquidity governance actions
/// (`common.TimeChallenge`).
pub fn time_challenge(
    context: &dyn AccountVmContext,
    method_name: &str,
    hash: &[u8],
    delay: u64,
) -> VmResult<TimeChallengeInfo> {
    let storage = context.storage();
    let mut time_challenge_info =
        definition::get_time_challenge_info_variable(&*storage, method_name)?.unwrap_or_else(
            || TimeChallengeInfo {
                method_name: GoString::from(method_name),
                params_hash: Hash::ZERO,
                challenge_start_height: 0,
            },
        );

    let params_hash = Hash::from_bytes(hash)?;
    let momentum = deal_with_err(context.get_frontier_momentum())
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;

    if time_challenge_info.params_hash == params_hash {
        if time_challenge_info
            .challenge_start_height
            .saturating_add(delay)
            >= momentum.height
        {
            return Err(VmError::TimeChallengeNotDue.into());
        } else {
            // Challenge satisfied: reset params_hash to zero.
            time_challenge_info.params_hash = Hash::ZERO;
        }
    } else {
        time_challenge_info.params_hash = params_hash;
        time_challenge_info.challenge_start_height = momentum.height;
    }

    deal_with_err(time_challenge_info.save(&*storage));
    Ok(time_challenge_info)
}

/// Returns the contract's security configuration, failing with
/// `Err(VmError::SecurityNotInitialized)` while fewer than `params.min_guardians` guardians are
/// nominated (`common.CheckSecurityInitialized`).
pub fn check_security_initialized(
    context: &dyn AccountVmContext,
) -> VmResult<SecurityInfoVariable> {
    let security_info =
        definition::get_security_info_variable_with_params(&*context.storage(), context.params())?;
    if security_info.guardians.len() < context.params().min_guardians {
        return Err(VmError::SecurityNotInitialized.into());
    }
    Ok(security_info)
}

/// Stricter `NominateGuardians` validation gated on `DynamicPlasmaSpork` (issue #229;
/// `common.CheckNominatedGuardians`).
///
/// Rejects sets smaller than `params.min_guardians`, larger than `params.max_guardians`, or
/// containing duplicate addresses.
pub fn check_nominated_guardians(guardians: &[Address], params: &ProtocolParams) -> VmResult<()> {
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
    use std::time::{Duration, SystemTime};

    use zenon_abi::constants::ALPHANET_PLASMA_TABLE;
    use zenon_abi::definition::{
        PillarInfo, PlasmaVariables, Spork, TokenInfo, COLLECT_REWARD_METHOD_NAME,
        DEPOSIT_QSR_METHOD_NAME, DONATE_METHOD_NAME, WITHDRAW_QSR_METHOD_NAME,
    };
    use zenon_chain::account::new_account_store;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Genesis, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::db::{new_mem_db, Db, Patch};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        AccountHeader, HashHeight, ImplementedSpork, PillarDelegationDetail, ZenonTokenStandard,
        PILLAR_CONTRACT,
    };
    use zenon_consensus::{ConsensusError, EpochStats, PillarReader};
    use zenon_nom::{DetailedMomentum, Momentum as NomMomentum, MomentumTransaction};

    use crate::vm_context::new_account_context_with_params;

    use super::*;

    struct TestMomentumStore {
        frontier: NomMomentum,
        pillars: Vec<PillarInfo>,
    }

    impl Genesis for TestMomentumStore {
        fn chain_identifier(&self) -> u64 {
            1
        }
        fn is_genesis_momentum(&self, _: Hash) -> bool {
            false
        }
        fn get_genesis_momentum(&self) -> NomMomentum {
            self.frontier.clone()
        }
        fn get_genesis_transaction(&self) -> MomentumTransaction {
            MomentumTransaction::new(self.frontier.clone(), Patch::new())
        }
        fn get_spork_address(&self) -> Option<Address> {
            None
        }
    }

    impl Momentum for TestMomentumStore {
        fn identifier(&self) -> HashHeight {
            self.frontier.identifier()
        }
        fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
            Ok(Some(self.frontier.clone()))
        }
        fn get_momentum_by_hash(&self, _: Hash) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_momentum_by_height(&self, _: u64) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn get_account_block(&self, _: AccountHeader) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_frontier_account_block(
            &self,
            _: Address,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_hash(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_block_by_height(
            &self,
            _: Address,
            _: u64,
        ) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_account_blocks_by_height(
            &self,
            _: Address,
            _: u64,
            _: u64,
        ) -> Result<Vec<AccountBlock>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_hash(
            &self,
            _: Hash,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentums_by_height(
            &self,
            _: u64,
            _: bool,
            _: u64,
        ) -> Result<Vec<NomMomentum>, ChainError> {
            Ok(Vec::new())
        }
        fn get_momentum_before_time(
            &self,
            _: SystemTime,
        ) -> Result<Option<NomMomentum>, ChainError> {
            Ok(None)
        }
        fn prefetch_momentum(&self, _: &NomMomentum) -> Result<DetailedMomentum, ChainError> {
            unreachable!()
        }
        fn get_block_which_receives(&self, _: Hash) -> Result<Option<AccountBlock>, ChainError> {
            Ok(None)
        }
        fn get_block_confirmation_height(&self, _: Hash) -> Result<u64, ChainError> {
            Ok(0)
        }
        fn get_all_defined_sporks(&self) -> Result<Vec<Spork>, ChainError> {
            Ok(Vec::new())
        }
        fn get_active_pillars(&self) -> Result<Vec<PillarInfo>, ChainError> {
            Ok(self.pillars.clone())
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_plasma_variables(&self) -> Result<PlasmaVariables, ChainError> {
            Ok(PlasmaVariables::default())
        }
        fn get_token_info_by_ts(&self, _: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
            unreachable!()
        }
        fn compute_pillar_delegations(&self) -> Result<Vec<PillarDelegationDetail>, ChainError> {
            Ok(Vec::new())
        }
        fn get_account_store(&self, _: Address) -> Arc<dyn Account> {
            unreachable!()
        }
        fn get_account_db(&self, _: Address) -> Arc<dyn Db> {
            unreachable!()
        }
        fn get_account_mailbox(&self, _: Address) -> Arc<dyn AccountMailbox> {
            unreachable!()
        }
        fn snapshot(&self) -> Arc<dyn Momentum> {
            unreachable!()
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
        fn add_account_block_transaction(
            &self,
            _: AccountHeader,
            _: Option<&Patch>,
        ) -> Result<(), ChainError> {
            Ok(())
        }
    }

    struct TestPillarReader {
        ticker: Arc<dyn Ticker>,
    }

    impl PillarReader for TestPillarReader {
        fn get_pillar_weights(&self) -> Result<HashMap<String, BigInt>, ConsensusError> {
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

    struct NoSporkCache;

    impl Cache for NoSporkCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, _: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(false)
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    fn make_ctx(height: u64, ts_unix: u64, params: Arc<ProtocolParams>) -> impl AccountVmContext {
        let mut m = NomMomentum {
            height,
            timestamp_unix: ts_unix,
            ..Default::default()
        };
        m.ensure_cache();
        let m_store: Arc<dyn Momentum> = Arc::new(TestMomentumStore {
            frontier: m,
            pillars: Vec::new(),
        });
        let a_store = new_account_store(PILLAR_CONTRACT, new_mem_db());
        let ticker: Arc<dyn Ticker> = Arc::new(new_ticker(
            unix_secs_to_system_time(1_000),
            Duration::from_secs(100),
        ));
        let reader: Arc<dyn PillarReader> = Arc::new(TestPillarReader { ticker });
        new_account_context_with_params(
            Some(m_store),
            Some(a_store),
            Some(Arc::new(NoSporkCache)),
            Some(reader),
            params,
        )
    }

    #[test]
    fn reward_deposit_and_collect_and_le_history_key() {
        let user = Address::parse("z1qph8dkja68pg3g6j4spwk9re0kjdkul0amwqnt").unwrap();
        let params = Arc::new(ProtocolParams::default());
        let mut ctx = make_ctx(10, 2_000, Arc::clone(&params));

        let reward = RewardDeposit {
            address: user,
            znn: BigInt::from(500),
            qsr: BigInt::from(250),
        };
        add_reward(&ctx, 7, &reward);

        // Verify LE epoch history storage key (`[132] || address[20] || le_u64(7)`).
        let expected_key = definition::get_reward_deposit_history_entry_key(7, &user);
        assert_eq!(&expected_key[1 + 20..], &7u64.to_le_bytes());
        let hist = definition::get_reward_deposit_history(&*ctx.storage(), 7, &user).unwrap();
        assert_eq!(hist.znn, BigInt::from(500));
        assert_eq!(hist.qsr, BigInt::from(250));

        let method = CollectRewardMethod {
            method_name: COLLECT_REWARD_METHOD_NAME,
            plasma: ALPHANET_PLASMA_TABLE.embedded_simple,
        };
        let mut send = AccountBlock {
            address: user,
            to_address: PILLAR_CONTRACT,
            data: ABI_COMMON.pack_method_panic(COLLECT_REWARD_METHOD_NAME, &[]),
            ..Default::default()
        };
        let descendants = method.receive_block(&mut ctx, &mut send).unwrap();
        assert_eq!(descendants.len(), 2);
        assert_eq!(descendants[0].to_address, TOKEN_CONTRACT);
        assert_eq!(descendants[0].token_standard, ZNN_TOKEN_STANDARD);
        assert_eq!(descendants[1].to_address, TOKEN_CONTRACT);
        assert_eq!(descendants[1].token_standard, ZNN_TOKEN_STANDARD);

        // Second claim fails with NothingToWithdraw
        let err = method.receive_block(&mut ctx, &mut send).unwrap_err();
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
        let mut dep_send = AccountBlock {
            address: user,
            to_address: PILLAR_CONTRACT,
            amount: BigInt::from(100),
            token_standard: QSR_TOKEN_STANDARD,
            data: ABI_COMMON.pack_method_panic(DEPOSIT_QSR_METHOD_NAME, &[]),
            ..Default::default()
        };
        assert!(dep
            .receive_block(&mut ctx, &mut dep_send)
            .unwrap()
            .is_empty());

        assert!(check_and_consume_qsr(&ctx, user, &BigInt::from(101))
            .unwrap_err()
            .is_vm_error(VmError::NotEnoughDepositedQsr));
        check_and_consume_qsr(&ctx, user, &BigInt::from(40)).unwrap();

        let wd = WithdrawQsrMethod {
            method_name: WITHDRAW_QSR_METHOD_NAME,
        };
        let mut wd_send = AccountBlock {
            address: user,
            to_address: PILLAR_CONTRACT,
            amount: BigInt::ZERO,
            data: ABI_COMMON.pack_method_panic(WITHDRAW_QSR_METHOD_NAME, &[]),
            ..Default::default()
        };
        let out = wd.receive_block(&mut ctx, &mut wd_send).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].amount, BigInt::from(60));
        assert_eq!(out[0].token_standard, QSR_TOKEN_STANDARD);
        assert!(wd
            .receive_block(&mut ctx, &mut wd_send)
            .unwrap_err()
            .is_vm_error(VmError::NothingToWithdraw));

        let donate = DonateMethod {
            method_name: DONATE_METHOD_NAME,
        };
        let mut zero_donate = AccountBlock {
            address: user,
            to_address: PILLAR_CONTRACT,
            amount: BigInt::ZERO,
            data: ABI_COMMON.pack_method_panic(DONATE_METHOD_NAME, &[]),
            ..Default::default()
        };
        assert!(donate
            .receive_block(&mut ctx, &mut zero_donate)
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

        let ctx_due = make_ctx(10, 1_100, Arc::clone(&params));
        check_and_perform_update(&ctx_due).unwrap();
        assert!(can_perform_update(&ctx_due)
            .unwrap_err()
            .is_vm_error(VmError::UpdateTooRecent));

        // Epoch ratchet: epoch 0 ends at 1_000 + 100 = 1_100; reward_time_limit = 50 -> due at 1_150
        let mut epoch = LastEpochUpdate { last_epoch: -1 };
        let ctx_too_soon = make_ctx(10, 1_149, Arc::clone(&params));
        assert!(can_perform_epoch_update(&ctx_too_soon, &epoch)
            .unwrap_err()
            .is_vm_error(VmError::EpochUpdateTooRecent));

        let ctx_epoch_due = make_ctx(10, 1_150, Arc::clone(&params));
        check_and_perform_update_epoch(&ctx_epoch_due, &mut epoch).unwrap();
        assert_eq!(epoch.last_epoch, 0);

        // Time challenge strictly requires > delay momentums
        let h = Hash::new(b"params");
        let tc1 = time_challenge(&ctx_due, "Halt", h.bytes(), 5).unwrap();
        assert_eq!(tc1.params_hash, h);
        assert_eq!(tc1.challenge_start_height, 10);
        // At height 10 (10 + 5 >= 10) -> ErrTimeChallengeNotDue
        assert!(time_challenge(&ctx_due, "Halt", h.bytes(), 5)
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

    struct DynamicPlasmaCache {
        dp_active: bool,
    }

    impl Cache for DynamicPlasmaCache {
        fn identifier(&self) -> HashHeight {
            HashHeight::ZERO
        }
        fn get_stake_beneficial_amount(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn get_chain_plasma(&self, _: Address) -> Result<BigInt, ChainError> {
            Ok(BigInt::ZERO)
        }
        fn is_spork_active(&self, spork: &ImplementedSpork) -> Result<bool, ChainError> {
            Ok(self.dp_active && *spork == ProtocolParams::default().spork_ids.dynamic_plasma)
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    #[test]
    fn pillar_voting_expired_project_and_security_init() {
        use zenon_abi::definition::{
            Project, SecurityInfoVariable, VotableHash, VOTE_BY_NAME_METHOD_NAME,
            VOTE_BY_PROD_ADDRESS_METHOD_NAME,
        };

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
            amount: BigInt::ZERO,
            registration_time: 0,
            revoke_time: 0,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
            pillar_type: 0,
        };

        let make_voting_ctx = |ts_unix: u64, dp_active: bool| {
            let mut m = NomMomentum {
                height: 20,
                timestamp_unix: ts_unix,
                ..Default::default()
            };
            m.ensure_cache();
            let m_store: Arc<dyn Momentum> = Arc::new(TestMomentumStore {
                frontier: m,
                pillars: vec![pillar.clone()],
            });
            let a_store = new_account_store(PILLAR_CONTRACT, new_mem_db());
            let ticker: Arc<dyn Ticker> = Arc::new(new_ticker(
                unix_secs_to_system_time(1_000),
                Duration::from_secs(100),
            ));
            let reader: Arc<dyn PillarReader> = Arc::new(TestPillarReader { ticker });
            new_account_context_with_params(
                Some(m_store),
                Some(a_store),
                Some(Arc::new(DynamicPlasmaCache { dp_active })),
                Some(reader),
                Arc::clone(&params),
            )
        };

        // Active project at t=1050 (creation=1000, voting_period=100 -> expires after 1100)
        let project_id = Hash::new(b"proj-1");
        let project = Project {
            id: project_id,
            owner: stake_addr,
            name: GoString::from("P1"),
            description: GoString::from("desc"),
            url: GoString::from("https://example.com"),
            znn_funds_needed: BigInt::ZERO,
            qsr_funds_needed: BigInt::ZERO,
            creation_timestamp: 1_000,
            last_update_timestamp: 1_000,
            status: 0,
            phase_ids: Vec::new(),
        };

        let mut ctx = make_voting_ctx(1_050, true);
        VotableHash {
            id: project_id,
            exists: true,
        }
        .save(&*ctx.storage());
        project.save(&*ctx.storage());

        // VoteByName succeeds for stake_addr
        let by_name = VoteByNameMethod {
            method_name: VOTE_BY_NAME_METHOD_NAME,
        };
        let mut send_name = AccountBlock {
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
        by_name.receive_block(&mut ctx, &mut send_name).unwrap();

        // VoteByProdAddress succeeds for prod_addr, fails for wrong caller
        let by_prod = VoteByProdAddressMethod {
            method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
        };
        let mut send_prod = AccountBlock {
            address: prod_addr,
            to_address: PILLAR_CONTRACT,
            data: ABI_COMMON.pack_method_panic(
                VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                &[project_id.into(), 1u8.into()],
            ),
            ..Default::default()
        };
        by_prod.receive_block(&mut ctx, &mut send_prod).unwrap();

        let mut wrong_caller = send_prod.clone();
        wrong_caller.address = stake_addr;
        assert!(by_prod
            .receive_block(&mut ctx, &mut wrong_caller)
            .unwrap_err()
            .is_vm_error(VmError::ForbiddenParam));

        // Expired project at t=1101 rejected when DP spork is active
        let mut ctx_expired = make_voting_ctx(1_101, true);
        VotableHash {
            id: project_id,
            exists: true,
        }
        .save(&*ctx_expired.storage());
        project.save(&*ctx_expired.storage());
        assert!(by_name
            .receive_block(&mut ctx_expired, &mut send_name)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));
        assert!(by_prod
            .receive_block(&mut ctx_expired, &mut send_prod)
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
        sec.save(&*ctx.storage()).unwrap();
        assert_eq!(check_security_initialized(&ctx).unwrap().guardians.len(), 2);

        // Regression (#222 #3): extreme epoch / project / reward_time_limit values never panic
        // and DonateMethod rejects negative amounts.
        let mut extreme_params = ProtocolParams::alphanet();
        extreme_params.reward_time_limit = i64::MAX;
        extreme_params.accelerator_project_voting_period = i64::MAX;
        let ctx_extreme = make_ctx(10, 2_000, Arc::new(extreme_params));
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
            znn_funds_needed: BigInt::ZERO,
            qsr_funds_needed: BigInt::ZERO,
            creation_timestamp: i64::MAX,
            last_update_timestamp: i64::MAX,
            status: 0,
            phase_ids: Vec::new(),
        };
        extreme_proj.save(&*ctx_extreme.storage());
        assert!(reject_expired_project_vote(&ctx_extreme, extreme_proj_id).is_ok());

        let donate = DonateMethod {
            method_name: DONATE_METHOD_NAME,
        };
        let mut neg_donate = AccountBlock {
            address: stake_addr,
            to_address: PILLAR_CONTRACT,
            amount: BigInt::from(-1),
            data: ABI_COMMON.pack_method_panic(DONATE_METHOD_NAME, &[]),
            ..Default::default()
        };
        assert!(donate
            .validate_send_block(&mut neg_donate, &ProtocolParams::default())
            .unwrap_err()
            .is_vm_error(VmError::InvalidTokenOrAmount));
    }
}
