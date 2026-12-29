//! Pillar embedded-contract implementation (`Register`, `RegisterLegacy`, `Revoke`,
//! `UpdatePillar`, `Delegate`, `Undelegate`, `Update`).
//!
//! 1:1 port of Go `vm/embedded/implementation/pillars.go` (plus `pillar_epoch_terms_test.go` and
//! the pillar cases of `epoch_reward_bound_test.go`), including:
//! - `EpochRewardTermsSpork` scheduling, pruning, and settlement (`PillarEpochTerms` BE keys)
//! - `PillarEpochHistory` (LE epoch keys)
//! - Legacy secp256k1 swap signature verification & key-id derivation (`RegisterLegacy`)

use std::collections::BTreeMap;

use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    pillar_reward_per_momentum_for_params, PlasmaTable, VmError, PILLAR_NAME_LENGTH_MAX,
    PILLAR_QSR_STAKE_BASE_AMOUNT, PILLAR_QSR_STAKE_INCREASE_AMOUNT, PILLAR_STAKE_AMOUNT,
};
use zenon_abi::definition::{
    self, DefinitionError, DelegationInfo, LegacyRegisterParam, PillarEpochHistory,
    PillarEpochTerms, PillarInfo, ProducingPillar, RegisterParam, RewardDeposit, ABI_PILLARS,
    ABI_TOKEN, BURN_METHOD_NAME, LEGACY_PILLAR_TYPE, NORMAL_PILLAR_TYPE,
};
use zenon_abi::GoString;
use zenon_common::ascii::is_valid_pillar_name;
use zenon_common::crypto::{
    decode_base64_go_std, hash160, hash_sha256_bytes, secp256k1_recover_pubkey,
};
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U256, U768};
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{
    Address, Hash, PILLAR_CONTRACT, QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_common::{zdebug, zerror, zinfo};
use zenon_consensus::EpochStats;
use zenon_nom::{AccountBlock, Momentum as NomMomentum, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::implementation::common::{
    add_reward, check_and_consume_qsr, check_and_perform_update, check_and_perform_update_epoch,
    fits_u256,
};
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::{AccountExecCtx, EmbeddedVmCtx};

const SWAP_HASH_HEADER: &str = "Zenon secp256k1 signature:";
const SWAP_LEGACY_PILLAR_MESSAGE: &str = "ZNN swap retrieve legacy pillar";

fn serialize_swap_string(txt: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + txt.len());
    out.push(txt.len() as u8);
    out.extend_from_slice(txt.as_bytes());
    out
}

fn get_legacy_pillar_swap_message(pub_key_str: &str, addr: Address) -> [u8; 32] {
    let body = format!("{SWAP_LEGACY_PILLAR_MESSAGE} {pub_key_str} {addr}");
    let mut data = serialize_swap_string(SWAP_HASH_HEADER);
    data.extend_from_slice(&serialize_swap_string(&body));
    let first = hash_sha256_bytes(&data);
    hash_sha256_bytes(&first)
}

/// Derives the 32-byte legacy key-id hash (`SHA256(RIPEMD160(SHA256(compressed_pubkey)))`) from a
/// 65-byte uncompressed secp256k1 public key (`implementation.PubKeyToKeyIdHash`).
pub(crate) fn pub_key_to_key_id_hash(pub_key: &[u8]) -> Hash {
    let mut compressed = [0u8; 33];
    compressed[0] = 0x02 | (pub_key[64] & 1);
    compressed[1..33].copy_from_slice(&pub_key[1..33]);
    let key_id = hash160(&compressed);
    let digest = hash_sha256_bytes(&key_id);
    Hash::from_bytes(&digest).expect("32-byte sha256 digest")
}

/// Verifies a legacy pillar registration signature (`implementation.CheckSwapSignature` with
/// `SwapRetrieveLegacyPillar`).
fn check_legacy_pillar_swap_signature(
    addr: Address,
    pub_key_raw: &GoString,
    signature_raw: &GoString,
) -> ExecResult<()> {
    let pub_key_str =
        std::str::from_utf8(pub_key_raw.as_bytes()).map_err(|_| VmError::InvalidB64Decode)?;
    let pub_key = decode_base64_go_std(pub_key_str).map_err(|_| VmError::InvalidB64Decode)?;
    if pub_key.len() != 65 {
        return Err(VmError::InvalidB64Decode.into());
    }

    let sig_str =
        std::str::from_utf8(signature_raw.as_bytes()).map_err(|_| VmError::InvalidB64Decode)?;
    let sig = decode_base64_go_std(sig_str).map_err(|_| VmError::InvalidB64Decode)?;
    if sig.len() != 65 {
        return Err(VmError::InvalidSignature.into());
    }

    let message = get_legacy_pillar_swap_message(pub_key_str, addr);

    // Transform signature from Old Znn-style [header || R || S] to [R || S || V] (wrapping sub 31).
    let header = sig[0].wrapping_sub(31);
    let mut reordered = [0u8; 65];
    reordered[..64].copy_from_slice(&sig[1..65]);
    reordered[64] = header;

    let recovered =
        secp256k1_recover_pubkey(&message, &reordered).map_err(|_| VmError::InvalidSignature)?;
    if recovered.as_slice() != pub_key.as_slice() {
        return Err(VmError::InvalidSignature.into());
    }
    Ok(())
}

/// Performs static validation on a pillar name (`implementation.checkPillarNameStatic`).
pub fn check_pillar_name_static(name: &GoString) -> ExecResult<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > PILLAR_NAME_LENGTH_MAX {
        return Err(VmError::InvalidName.into());
    }
    let Ok(s) = std::str::from_utf8(bytes) else {
        return Err(VmError::InvalidName.into());
    };
    if !is_valid_pillar_name(s) {
        return Err(VmError::InvalidName.into());
    }
    Ok(())
}

/// Returns `Ok(())` if `producing` is unused or previously belonged to `name`.
fn check_available_producing_address(
    ctx: &EmbeddedVmCtx<'_>,
    producing: Address,
    name: &GoString,
) -> ExecResult<()> {
    let prod_name = match definition::get_producing_pillar_name(&ctx.storage(), producing) {
        Ok(p) => p,
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => return Ok(()),
        Err(err) => return Err(ExecError::from_dwe_def(err)),
    };

    if prod_name.name == *name {
        Ok(())
    } else {
        Err(VmError::NotUnique.into())
    }
}

fn check_pillar_percentages(param: &RegisterParam) -> ExecResult<()> {
    if param.give_block_reward_percentage > 100 || param.give_delegate_reward_percentage > 100 {
        return Err(VmError::ForbiddenParam.into());
    }
    Ok(())
}

fn check_and_register_pillar(
    ctx: &mut EmbeddedVmCtx<'_>,
    param: &RegisterParam,
    owner_address: Address,
    pillar_type: u8,
) -> ExecResult<()> {
    check_pillar_name_static(&param.name)?;
    check_pillar_percentages(param)?;

    match definition::get_pillar_info(&ctx.storage(), &param.name) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => {}
        Ok(_) => return Err(VmError::NotUnique.into()),
        Err(err) => return Err(ExecError::from_dwe_def(err)),
    }

    check_available_producing_address(ctx, param.producer_address, &param.name)?;

    let momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;

    let pillar = PillarInfo {
        name: param.name.clone(),
        block_producing_address: param.producer_address,
        reward_withdraw_address: param.reward_address,
        stake_address: owner_address,
        amount: I512::from_uint(PILLAR_STAKE_AMOUNT.widen::<8>()),
        registration_time: system_time_to_unix_secs(momentum.timestamp_time()),
        revoke_time: 0,
        give_block_reward_percentage: param.give_block_reward_percentage,
        give_delegate_reward_percentage: param.give_delegate_reward_percentage,
        pillar_type,
    };
    pillar
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;

    let producing = ProducingPillar {
        producing: param.producer_address,
        name: param.name.clone(),
    };
    producing
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;
    Ok(())
}

/// Returns `PILLAR_QSR_STAKE_BASE_AMOUNT + PILLAR_QSR_STAKE_INCREASE_AMOUNT * len(active normal pillars)`
/// (`implementation.GetQsrCostForNextPillar`).
pub fn get_qsr_cost_for_next_pillar(ctx: &(impl AccountExecCtx + ?Sized)) -> ExecResult<U256> {
    let pillars_list = definition::get_pillars_list(&ctx.storage(), true, NORMAL_PILLAR_TYPE)
        .map_err(ExecError::from_dwe_def)?;
    let num_pillars = u64::try_from(pillars_list.len())
        .map_err(|_| ExecError::vm_panic("active pillar count exceeds u64"))?;
    let increase = PILLAR_QSR_STAKE_INCREASE_AMOUNT
        .checked_mul_u64(num_pillars)
        .ok_or_else(|| ExecError::vm_panic("pillar qsr increase overflow"))?;
    PILLAR_QSR_STAKE_BASE_AMOUNT
        .checked_add(increase)
        .ok_or_else(|| ExecError::vm_panic("pillar qsr cost overflow"))
}

/// Returns `(true, time_while_can_revoke)` if `old` can currently be revoked at momentum `m`, or
/// `(false, time_until_can_revoke)` otherwise (`implementation.PillarGetRevokeStatus`).
pub fn pillar_get_revoke_status(
    old: &PillarInfo,
    m: &NomMomentum,
    params: &ProtocolParams,
) -> (bool, i64) {
    let lock = i128::from(params.pillar_epoch_lock_time);
    let revoke = i128::from(params.pillar_epoch_revoke_time);
    let window = lock + revoke;
    if window <= 0 {
        return (false, 0);
    }
    let now = i128::from(system_time_to_unix_secs(m.timestamp_time()));
    let epoch_time = (now - i128::from(old.registration_time)) % window;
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

/// `Register` embedded method (`implementation.RegisterMethod`): registers a normal pillar,
/// locking `PILLAR_STAKE_AMOUNT` ZNN and burning the current QSR cost via the token contract.
#[derive(Debug, Clone, Copy)]
pub struct RegisterMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for RegisterMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        // Include burn transaction.
        Ok(plasma_table.embedded_simple.saturating_mul(2))
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = RegisterParam::unpack(self.method_name, &block.data)
            .map_err(|_| VmError::UnpackError)?;

        check_pillar_name_static(&param.name)?;
        check_pillar_percentages(&param)?;

        if block.token_standard != ZNN_TOKEN_STANDARD
            || block.amount != WireInt::from_u256(PILLAR_STAKE_AMOUNT)
        {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = param
            .pack(self.method_name)
            .map_err(ExecError::from_dwe_def)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let param = RegisterParam::unpack(self.method_name, &send_block.data)
            .map_err(ExecError::from_dwe_def)?;
        let required_pillar_qsr_amount = get_qsr_cost_for_next_pillar(ctx)?;

        check_and_register_pillar(ctx, &param, send_block.address, NORMAL_PILLAR_TYPE)?;
        check_and_consume_qsr(
            ctx,
            send_block.address,
            I512::from_uint(required_pillar_qsr_amount.widen::<8>()),
        )?;

        Ok(vec![AccountBlock {
            address: PILLAR_CONTRACT,
            to_address: TOKEN_CONTRACT,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_u256(required_pillar_qsr_amount),
            token_standard: QSR_TOKEN_STANDARD,
            data: ABI_TOKEN.pack_method_panic(BURN_METHOD_NAME, &[]),
            ..Default::default()
        }])
    }
}

/// `RegisterLegacy` embedded method (`implementation.LegacyRegisterMethod`): registers a legacy
/// pillar against a pre-allocated swap slot at flat `PILLAR_QSR_STAKE_BASE_AMOUNT`.
#[derive(Debug, Clone, Copy)]
pub struct LegacyRegisterMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for LegacyRegisterMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        // Include burn transaction.
        Ok(plasma_table.embedded_simple.saturating_mul(2))
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = LegacyRegisterParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;

        check_pillar_name_static(&param.register.name)?;
        check_pillar_percentages(&param.register)?;
        check_legacy_pillar_swap_signature(block.address, &param.public_key, &param.signature)?;

        if block.token_standard != ZNN_TOKEN_STANDARD
            || block.amount != WireInt::from_u256(PILLAR_STAKE_AMOUNT)
        {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = param.pack().map_err(ExecError::from_dwe_def)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let param =
            LegacyRegisterParam::unpack(&send_block.data).map_err(ExecError::from_dwe_def)?;

        let pub_key_str = std::str::from_utf8(param.public_key.as_bytes())
            .map_err(|_| VmError::InvalidB64Decode)?;
        let public_key =
            decode_base64_go_std(pub_key_str).map_err(|_| VmError::InvalidB64Decode)?;
        if public_key.len() != 65 {
            return Err(VmError::InvalidB64Decode.into());
        }

        let mut legacy_entry = match definition::get_legacy_pillar_entry(
            &ctx.storage(),
            pub_key_to_key_id_hash(&public_key),
        ) {
            Ok(entry) => entry,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::NotEnoughSlots.into());
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        };

        if legacy_entry.pillar_count == 0 && ctx.is_dynamic_plasma_spork_enforced()? {
            return Err(VmError::NotEnoughSlots.into());
        }

        // Before the spork an empty entry wraps to 255 slots, as in Go (go-zenon-v1 #161).
        legacy_entry.pillar_count = legacy_entry.pillar_count.wrapping_sub(1);
        if legacy_entry.pillar_count == 0 {
            legacy_entry
                .delete(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        } else {
            legacy_entry
                .save(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }

        let required_pillar_qsr_amount = PILLAR_QSR_STAKE_BASE_AMOUNT;

        check_and_register_pillar(ctx, &param.register, send_block.address, LEGACY_PILLAR_TYPE)?;
        check_and_consume_qsr(
            ctx,
            send_block.address,
            I512::from_uint(required_pillar_qsr_amount.widen::<8>()),
        )?;

        Ok(vec![AccountBlock {
            address: PILLAR_CONTRACT,
            to_address: TOKEN_CONTRACT,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_u256(required_pillar_qsr_amount),
            token_standard: QSR_TOKEN_STANDARD,
            data: ABI_TOKEN.pack_method_panic(BURN_METHOD_NAME, &[]),
            ..Default::default()
        }])
    }
}

/// `Revoke` embedded method (`implementation.RevokeMethod`): permanently revokes an active pillar
/// during its revoke window and refunds `PILLAR_STAKE_AMOUNT` ZNN to its stake address.
#[derive(Debug, Clone, Copy)]
pub struct RevokeMethod {
    pub method_name: &'static str,
}

impl RevokeMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<GoString> {
        let mut vals = ABI_PILLARS
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let name = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_go_string()
            .map_err(|_| VmError::UnpackError)?;
        Ok(name)
    }
}

impl EmbeddedMethod for RevokeMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let name = self.unpack(&block.data)?;
        check_pillar_name_static(&name)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_PILLARS
            .pack_method(self.method_name, &[AbiValue::from(&name)])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let name = self
            .unpack(&send_block.data)
            .map_err(|err| ExecError::vm_panic(err.to_string()))?;
        let mut pillar = match definition::get_pillar_info(&ctx.storage(), &name) {
            Ok(p) => p,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        };

        if !pillar.is_active() {
            return Err(VmError::NotActive.into());
        }
        if pillar.stake_address != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let (status, _) = pillar_get_revoke_status(&pillar, &momentum, ctx.params());
        if !status {
            return Err(VmError::RevokeNotDue.into());
        }

        pillar.revoke_time = system_time_to_unix_secs(momentum.timestamp_time());
        pillar.amount = I512::ZERO;
        pillar
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        Ok(vec![AccountBlock {
            address: PILLAR_CONTRACT,
            to_address: pillar.stake_address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::from_u256(PILLAR_STAKE_AMOUNT),
            token_standard: ZNN_TOKEN_STANDARD,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

#[derive(Debug, Clone, Copy)]
struct PillarEpochReward {
    delegation_reward: I512,
    block_reward: I512,
    total_reward: I512,
    produced_block_num: i32,
    expected_block_num: i32,
    weight: I512,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RewardSplit {
    give_block: u8,
    give_delegate: u8,
}

/// Returns the index of the record in `records` (sorted ascending by `effective_epoch`) that
/// governs `epoch`: the highest `effective_epoch <= epoch`, or `None` if no record covers `epoch`
/// (`implementation.governingTermsIndex`).
pub(crate) fn governing_terms_index(records: &[PillarEpochTerms], epoch: u64) -> Option<usize> {
    let mut governing = None;
    for (i, record) in records.iter().enumerate() {
        if record.effective_epoch > epoch {
            break;
        }
        governing = Some(i);
    }
    governing
}

/// Resolves the reward split for `pillar` in `epoch`, pruning obsolete `PillarEpochTerms` records
/// below the governing record once `EpochRewardTermsSpork` is enforced (`implementation.epochRewardSplit`).
fn epoch_reward_split(
    ctx: &mut EmbeddedVmCtx<'_>,
    terms_enforced: bool,
    pillar: &PillarInfo,
    epoch: u64,
) -> ExecResult<RewardSplit> {
    let split = RewardSplit {
        give_block: pillar.give_block_reward_percentage,
        give_delegate: pillar.give_delegate_reward_percentage,
    };
    if !terms_enforced {
        return Ok(split);
    }
    let records = definition::get_pillar_epoch_terms_list(&ctx.storage(), &pillar.name)
        .map_err(ExecError::from_dwe_def)?;
    let Some(governing) = governing_terms_index(&records, epoch) else {
        return Ok(split);
    };
    for rec in &records[..governing] {
        rec.delete(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
    }
    Ok(RewardSplit {
        give_block: records[governing].give_block_reward_percentage,
        give_delegate: records[governing].give_delegate_reward_percentage,
    })
}

/// Settles `epoch` for every pillar in its consensus statistics (`pillar.settlePillarEpoch` in
/// go-zenon-v1).
fn compute_detailed_pillar_reward(ctx: &mut EmbeddedVmCtx<'_>, epoch: u64) -> ExecResult<()> {
    let Some(stats) = ctx.epoch_stats(epoch)? else {
        // Missing statistics abort the block before DynamicPlasmaSpork and revert the call after
        // it (go-zenon-v1 #165).
        const MISSING: &str = "pillar: nil epoch stats";
        return Err(if ctx.is_dynamic_plasma_spork_enforced()? {
            ExecError::revert_msg(MISSING)
        } else {
            ExecError::vm_panic(MISSING)
        });
    };
    let details = ctx.get_pillar_delegations_by_epoch(epoch)?;
    let unknown = details
        .keys()
        .filter(|name| !stats.pillars.contains_key(*name))
        .min();
    if let Some(name) = unknown {
        return Err(ExecError::revert_msg(format!(
            "pillar {name} in delegations missing from epoch stats"
        )));
    }

    let terms_enforced = ctx.is_epoch_reward_terms_spork_enforced()?;
    let i512_100 = I512::from_u64(100);
    // Settle in name order so that the first failure is the same on every node.
    let mut names: Vec<&String> = stats.pillars.keys().collect();
    names.sort();
    for name in names {
        let pillar = match definition::get_pillar_info(&ctx.storage(), name) {
            Ok(pillar) => pillar,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(ExecError::revert_msg(format!(
                    "pillar {name} missing from storage"
                )));
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        };
        let reward = compute_pillar_reward_for_epoch(&stats, name, ctx.params())?;
        let split = epoch_reward_split(ctx, terms_enforced, &pillar, epoch)?;

        // Record pillar percentages in DB for historic reasons.
        PillarEpochHistory {
            name: pillar.name.clone(),
            epoch,
            give_block_reward_percentage: split.give_block,
            give_delegate_reward_percentage: split.give_delegate,
            produced_block_num: reward.produced_block_num,
            expected_block_num: reward.expected_block_num,
            weight: reward.weight,
        }
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;

        // toGive = (split.giveBlock * reward.BlockReward + split.giveDelegate * reward.DelegationReward) / 100
        let block_part = I512::from_u64(u64::from(split.give_block))
            .checked_mul(reward.block_reward)
            .ok_or_else(|| ExecError::vm_panic("pillar block reward split overflow"))?;
        let del_part = I512::from_u64(u64::from(split.give_delegate))
            .checked_mul(reward.delegation_reward)
            .ok_or_else(|| ExecError::vm_panic("pillar delegation reward split overflow"))?;
        let to_backers = block_part
            .checked_add(del_part)
            .ok_or_else(|| ExecError::vm_panic("pillar reward split sum overflow"))?
            .trunc_div(i512_100)
            .ok_or_else(|| ExecError::vm_panic("pillar reward split division by zero"))?;
        // Rewards to pillar: total - toGive.
        let pillar_znn = reward
            .total_reward
            .checked_sub(to_backers)
            .ok_or_else(|| ExecError::vm_panic("pillar reward remainder underflow"))?;

        let detail = details.get(name);
        let mut backers_amount = I512::ZERO;
        for &amount in detail.iter().flat_map(|d| d.backers.values()) {
            backers_amount = backers_amount
                .checked_add(amount)
                .ok_or_else(|| ExecError::vm_panic("pillar backers_amount sum overflow"))?;
        }

        // No weight: all rewards go to the pillar reward address. Before DynamicPlasmaSpork a
        // pillar without any delegation entry loses the backers' part (go-zenon-v1 #165).
        if backers_amount.is_zero() {
            let znn = if detail.is_some() || ctx.is_dynamic_plasma_spork_enforced()? {
                pillar_znn
                    .checked_add(to_backers)
                    .ok_or_else(|| ExecError::vm_panic("pillar total reward overflow"))?
            } else {
                pillar_znn
            };
            pay_pillar_share(ctx, epoch, pillar.reward_withdraw_address, znn)?;
            continue;
        }
        pay_pillar_share(ctx, epoch, pillar.reward_withdraw_address, pillar_znn)?;

        // Distribute proportionally to backers using exact U768 product (`to_backers * amount`
        // can reach up to 512 bits per `docs/NUMERIC_BOUNDS.md` rows #148–#151).
        let denom_u768: U768 = backers_amount.mag.widen::<12>();
        let ordered_backers: BTreeMap<_, _> = detail.iter().flat_map(|d| &d.backers).collect();
        for (&address, &amount) in ordered_backers {
            let num_u768 = to_backers
                .mag
                .widen::<12>()
                .checked_mul(amount.mag.widen::<12>())
                .ok_or_else(|| ExecError::vm_panic("pillar backer reward product overflow"))?;
            let (q, _) = num_u768
                .checked_div_rem(denom_u768)
                .ok_or_else(|| ExecError::vm_panic("pillar backer reward division by zero"))?;
            let q_u512 = q
                .try_narrow::<8>()
                .ok_or_else(|| ExecError::vm_panic("pillar backer reward exceeds U512"))?;
            let to_backer =
                I512::from_parts(to_backers.neg ^ amount.neg ^ backers_amount.neg, q_u512);
            pay_pillar_share(ctx, epoch, address, to_backer)?;
        }
    }

    Ok(())
}

/// Credits one ZNN share of a pillar settlement, reverting the call when the share does not fit
/// in 256 bits (`common.FromBigInt`, on both sides of DynamicPlasmaSpork).
fn pay_pillar_share(
    ctx: &mut EmbeddedVmCtx<'_>,
    epoch: u64,
    address: Address,
    znn: I512,
) -> ExecResult<()> {
    if !fits_u256(&znn) {
        return Err(ExecError::revert_msg("uint256 overflow"));
    }
    add_reward(
        ctx,
        epoch,
        &RewardDeposit {
            address,
            znn,
            qsr: I512::ZERO,
        },
    )
}

fn compute_pillar_reward_for_epoch(
    detail: &EpochStats,
    name: &str,
    params: &ProtocolParams,
) -> ExecResult<PillarEpochReward> {
    let mut reward = PillarEpochReward {
        delegation_reward: I512::ZERO,
        block_reward: I512::ZERO,
        total_reward: I512::ZERO,
        produced_block_num: 0,
        expected_block_num: 0,
        weight: I512::ZERO,
    };
    let Some(self_detail) = detail.pillars.get(name) else {
        return Ok(reward);
    };
    reward.weight = self_detail.weight;
    reward.produced_block_num = self_detail.block_num as i32;
    reward.expected_block_num = self_detail.expected_block_num as i32;
    if self_detail.expected_block_num == 0 {
        return Ok(reward);
    }

    let total_expected_block_num: u64 = detail
        .pillars
        .values()
        .fold(0u64, |acc, d| acc.wrapping_add(d.expected_block_num));

    let (delegation_rewards_per_block, block_producing_rewards_per_block) =
        pillar_reward_per_momentum_for_params(detail.epoch, params);

    if !detail.total_weight.is_zero() {
        let num = delegation_rewards_per_block
            .widen::<12>()
            .checked_mul_u64(self_detail.block_num)
            .ok_or_else(|| ExecError::vm_panic("pillar delegation reward overflow"))?
            .checked_mul(self_detail.weight.mag.widen::<12>())
            .ok_or_else(|| ExecError::vm_panic("pillar delegation reward overflow"))?
            .checked_mul_u64(total_expected_block_num)
            .ok_or_else(|| ExecError::vm_panic("pillar delegation reward overflow"))?;
        let (q1, _) = num.div_rem_u64(self_detail.expected_block_num);
        let (q2, _) = q1
            .checked_div_rem(detail.total_weight.mag.widen::<12>())
            .ok_or_else(|| ExecError::vm_panic("pillar total_weight division by zero"))?;
        let q2_u512 = q2
            .try_narrow::<8>()
            .ok_or_else(|| ExecError::vm_panic("pillar delegation reward exceeds U512"))?;
        reward.delegation_reward =
            I512::from_parts(self_detail.weight.neg ^ detail.total_weight.neg, q2_u512);
    }

    let block_mag = block_producing_rewards_per_block
        .widen::<8>()
        .checked_mul_u64(self_detail.block_num)
        .ok_or_else(|| ExecError::vm_panic("pillar block reward overflow"))?;
    reward.block_reward = I512::from_uint(block_mag);
    reward.total_reward = reward
        .block_reward
        .checked_add(reward.delegation_reward)
        .ok_or_else(|| ExecError::vm_panic("pillar total reward overflow"))?;

    zdebug!(target: targets::EMBEDDED, &format!("computed pillar-reward: contract=pillar epoch={} pillar_name={} block_reward={} delegation_reward={} total_weight={} self_weight={}", detail.epoch, name, reward.block_reward, reward.delegation_reward, detail.total_weight, self_detail.weight));
    Ok(reward)
}

pub(crate) fn update_pillar_rewards(ctx: &mut EmbeddedVmCtx<'_>) -> ExecResult<()> {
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
                zdebug!(target: targets::EMBEDDED, &format!("invalid update - rewards not due yet: contract=pillar epoch={}", last_epoch.last_epoch.saturating_add(1)));
                return Ok(());
            }
            Err(err) => {
                zerror!(target: targets::EMBEDDED, &format!("unknown panic: contract=pillar reason={}", err));
                return Err(err);
            }
        }
        compute_detailed_pillar_reward(ctx, last_epoch.last_epoch as u64)?;
    }
    if max_epochs != i32::MAX as usize {
        zdebug!(target: targets::EMBEDDED, &format!("reward update capped by MaxRewardEpochsPerCall: contract=pillar last_settled={}", last_epoch.last_epoch));
    }
    Ok(())
}

/// Schedules a give-percentage change to take effect from the epoch after the current frontier
/// epoch (`effective_epoch = cur_epoch + 1`), recording the baseline at epoch 0 if no terms
/// exist yet and pruning records strictly below the one governing `first_unsettled`
/// (`implementation.scheduleRewardTerms`).
fn schedule_reward_terms(
    ctx: &mut EmbeddedVmCtx<'_>,
    pillar: &PillarInfo,
    param: &RegisterParam,
) -> ExecResult<()> {
    let momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
    let effective_epoch = ctx
        .epoch_ticker()
        .to_tick(momentum.timestamp_time())
        .saturating_add(1);

    let last_epoch =
        definition::get_last_epoch_update(&ctx.storage()).map_err(ExecError::from_dwe_def)?;
    // LastEpoch is -1 before any epoch has been settled.
    let first_unsettled = last_epoch.last_epoch.saturating_add(1).max(0) as u64;

    let records = definition::get_pillar_epoch_terms_list(&ctx.storage(), &pillar.name)
        .map_err(ExecError::from_dwe_def)?;
    if records.is_empty() {
        PillarEpochTerms {
            name: pillar.name.clone(),
            effective_epoch: 0,
            give_block_reward_percentage: pillar.give_block_reward_percentage,
            give_delegate_reward_percentage: pillar.give_delegate_reward_percentage,
        }
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;
    } else if let Some(governing) = governing_terms_index(&records, first_unsettled) {
        for rec in &records[..governing] {
            rec.delete(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }
    }

    zinfo!(target: targets::EMBEDDED, &format!("scheduling pillar reward terms: contract=pillar pillar_name={} effective_epoch={} give_block={} give_delegate={}", String::from_utf8_lossy(pillar.name.as_bytes()), effective_epoch, param.give_block_reward_percentage, param.give_delegate_reward_percentage));

    PillarEpochTerms {
        name: pillar.name.clone(),
        effective_epoch,
        give_block_reward_percentage: param.give_block_reward_percentage,
        give_delegate_reward_percentage: param.give_delegate_reward_percentage,
    }
    .save(&mut ctx.storage_mut())
    .map_err(ExecError::from_dwe_def)?;
    Ok(())
}

/// `UpdatePillar` embedded method (`implementation.UpdatePillarMethod`): updates a pillar's
/// producing address, reward withdraw address, and reward split percentages.
#[derive(Debug, Clone, Copy)]
pub struct UpdatePillarMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdatePillarMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = RegisterParam::unpack(self.method_name, &block.data)
            .map_err(|_| VmError::UnpackError)?;

        check_pillar_name_static(&param.name)?;
        check_pillar_percentages(&param)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = param
            .pack(self.method_name)
            .map_err(ExecError::from_dwe_def)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let param = RegisterParam::unpack(self.method_name, &send_block.data)
            .map_err(ExecError::from_dwe_def)?;
        let mut pillar = match definition::get_pillar_info(&ctx.storage(), &param.name) {
            Ok(p) => p,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        };

        if pillar.stake_address != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        if !pillar.is_active() {
            return Err(VmError::NotActive.into());
        }

        if param.producer_address != pillar.block_producing_address {
            zinfo!(target: targets::EMBEDDED, &format!("Updating pillar producer address: contract=pillar pillar_name={} old_address={} new_address={}", String::from_utf8_lossy(param.name.as_bytes()), pillar.block_producing_address, param.producer_address));
            check_available_producing_address(ctx, param.producer_address, &param.name)?;

            pillar.block_producing_address = param.producer_address;
            let producing = ProducingPillar {
                producing: param.producer_address,
                name: param.name.clone(),
            };
            producing
                .save(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }

        if param.reward_address != pillar.reward_withdraw_address {
            zinfo!(target: targets::EMBEDDED, &format!("Updating pillar reward address: contract=pillar pillar_name={} old_address={} new_address={}", String::from_utf8_lossy(param.name.as_bytes()), pillar.reward_withdraw_address, param.reward_address));
            pillar.reward_withdraw_address = param.reward_address;
        }

        let percentages_changed = param.give_block_reward_percentage
            != pillar.give_block_reward_percentage
            || param.give_delegate_reward_percentage != pillar.give_delegate_reward_percentage;
        if percentages_changed && ctx.is_epoch_reward_terms_spork_enforced()? {
            schedule_reward_terms(ctx, &pillar, &param)?;
        }

        if param.give_block_reward_percentage != pillar.give_block_reward_percentage {
            zinfo!(target: targets::EMBEDDED, &format!("Updating pillar give-block-reward-percentage: contract=pillar pillar_name={} old={} new={}", String::from_utf8_lossy(param.name.as_bytes()), pillar.give_block_reward_percentage, param.give_block_reward_percentage));
            pillar.give_block_reward_percentage = param.give_block_reward_percentage;
        }

        if param.give_delegate_reward_percentage != pillar.give_delegate_reward_percentage {
            zinfo!(target: targets::EMBEDDED, &format!("Updating pillar give-delegate-reward-percentage: contract=pillar pillar_name={} old={} new={}", String::from_utf8_lossy(param.name.as_bytes()), pillar.give_delegate_reward_percentage, param.give_delegate_reward_percentage));
            pillar.give_delegate_reward_percentage = param.give_delegate_reward_percentage;
        }

        pillar
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;
        Ok(Vec::new())
    }
}

/// `Delegate` embedded method (`implementation.DelegateMethod`): points the sender's delegation
/// at an active named pillar (replacing any previous delegation).
#[derive(Debug, Clone, Copy)]
pub struct DelegateMethod {
    pub method_name: &'static str,
}

impl DelegateMethod {
    fn unpack(&self, data: &[u8]) -> ExecResult<GoString> {
        let mut vals = ABI_PILLARS
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        let name = vals
            .next()
            .ok_or(VmError::UnpackError)?
            .into_go_string()
            .map_err(|_| VmError::UnpackError)?;
        Ok(name)
    }
}

impl EmbeddedMethod for DelegateMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let name = self.unpack(&block.data)?;
        check_pillar_name_static(&name)?;
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_PILLARS
            .pack_method(self.method_name, &[AbiValue::from(&name)])
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;

        let name = self
            .unpack(&send_block.data)
            .map_err(|err| ExecError::vm_panic(err.to_string()))?;
        let pillar = match definition::get_pillar_info(&ctx.storage(), &name) {
            Ok(p) => p,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        };

        if !pillar.is_active() {
            return Err(VmError::NotActive.into());
        }

        DelegationInfo {
            backer: send_block.address,
            name: name.clone(),
        }
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;

        let momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        zinfo!(target: targets::EMBEDDED, &format!("delegating to pillar: contract=pillar address={} pillar_name={} height={}", send_block.address, String::from_utf8_lossy(name.as_bytes()), momentum.height));
        Ok(Vec::new())
    }
}

/// `Undelegate` embedded method (`implementation.UndelegateMethod`): removes the sender's
/// `DelegationInfo` entry.
#[derive(Debug, Clone, Copy)]
pub struct UndelegateMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UndelegateMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_PILLARS
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_PILLARS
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

        match definition::get_delegation_info(&ctx.storage(), send_block.address) {
            Ok(delegation) => {
                delegation
                    .delete(&mut ctx.storage_mut())
                    .map_err(ExecError::from_dwe_def)?;
                let momentum = ctx
                    .get_frontier_momentum()?
                    .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
                zinfo!(target: targets::EMBEDDED, &format!("undelegating to pillar: contract=pillar address={} height={}", send_block.address, momentum.height));
            }
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => return Err(ExecError::from_dwe_def(err)),
        }
        Ok(Vec::new())
    }
}

/// `Update` embedded method (`implementation.UpdateEmbeddedPillarMethod`): settles due pillar
/// reward epochs.
#[derive(Debug, Clone, Copy)]
pub struct UpdateEmbeddedPillarMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdateEmbeddedPillarMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_PILLARS
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_PILLARS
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
        update_pillar_rewards(ctx)?;
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io;
    use std::sync::Arc;

    use zenon_abi::constants::{
        pillar_reward_per_momentum, MAX_REWARD_EPOCHS_PER_CALL, REWARD_TIME_LIMIT,
    };
    use zenon_abi::definition::{
        LastEpochUpdate, LegacyPillarEntry, QsrDeposit, ANY_PILLAR_TYPE, DELEGATE_METHOD_NAME,
        LEGACY_REGISTER_METHOD_NAME, REGISTER_METHOD_NAME, REVOKE_METHOD_NAME,
        UNDELEGATE_METHOD_NAME, UPDATE_PILLAR_METHOD_NAME,
    };
    use zenon_chain::account::STORAGE_KEY_PREFIX;
    use zenon_chain::momentum::MomentumStore;
    use zenon_common::crypto::{
        encode_base64_std, secp256k1_pubkey_uncompressed, secp256k1_sign_prehash_recoverable,
    };
    use zenon_common::storage::{KvError, KvIter, KvRead, KvWrite, MemKv};
    use zenon_common::types::{PillarDelegation, PillarDelegationDetail, USER_ADDR_BYTE};
    use zenon_consensus::EpochPillarStats;
    use zenon_nom::BLOCK_TYPE_USER_SEND;
    use zenon_store::{
        FlatOverlay, KvIter as StoreKvIter, StateSnapshot, StateView, StoreError, TableId,
    };

    use crate::embedded::implementation::group_b::test_helpers::{
        GroupBTestHarness, SharedMemKv, SharedPillarReader, SharedSporkCache,
    };
    use crate::embedded::SporkFlags;
    use crate::vm_context::KvStateSnapshot;

    use super::*;

    const TERMS_PILLAR_NAME: &str = "terms-pillar";

    fn terms_test_address(b: u8) -> Address {
        let mut bytes = [0u8; 20];
        bytes[0] = USER_ADDR_BYTE;
        bytes[1] = b;
        bytes[19] = b;
        Address(bytes)
    }

    fn settle_time(epoch: u64) -> i64 {
        epoch as i64 + 1 + REWARD_TIME_LIMIT
    }

    fn new_pillar_harness(timestamp_unix: i64, dp_enforced: bool) -> GroupBTestHarness {
        let mut flags = SporkFlags::HTLC;
        if dp_enforced {
            flags |= SporkFlags::DYNAMIC_PLASMA;
        }
        GroupBTestHarness::with_all(
            PILLAR_CONTRACT,
            100,
            10,
            timestamp_unix,
            SporkFlags(flags),
            Arc::new(ProtocolParams::alphanet()),
            true,
        )
    }

    struct TermsHarness {
        h: GroupBTestHarness,
        dp_enforced: bool,
    }

    impl TermsHarness {
        fn new(terms_enforced: bool, give_block: u8, give_delegate: u8, last_epoch: u64) -> Self {
            let owner = terms_test_address(1);
            let reward_addr = terms_test_address(2);
            let backer = terms_test_address(3);

            let mut h = new_pillar_harness(0, true);
            if terms_enforced {
                h.set_terms_enforced(true);
            }

            PillarInfo {
                name: GoString::from(TERMS_PILLAR_NAME),
                block_producing_address: owner,
                reward_withdraw_address: reward_addr,
                stake_address: owner,
                amount: I512::from_uint(PILLAR_STAKE_AMOUNT.widen::<8>()),
                registration_time: 0,
                revoke_time: 0,
                give_block_reward_percentage: give_block,
                give_delegate_reward_percentage: give_delegate,
                pillar_type: NORMAL_PILLAR_TYPE,
            }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
            LastEpochUpdate { last_epoch: 0 }
                .save(&mut h.ctx.storage_mut())
                .unwrap();

            {
                let mut state = h.pillar_reader.state.lock();
                for e in 1..=last_epoch {
                    let mut pillars = HashMap::new();
                    pillars.insert(
                        TERMS_PILLAR_NAME.to_owned(),
                        EpochPillarStats {
                            epoch: e,
                            block_num: 10,
                            expected_block_num: 10,
                            weight: I512::from_u64(1000),
                            name: TERMS_PILLAR_NAME.to_owned(),
                        },
                    );
                    state.epoch_stats_map.insert(
                        e,
                        EpochStats {
                            epoch: e,
                            pillars,
                            total_weight: I512::from_u64(1000),
                            total_blocks: 10,
                        },
                    );
                    let mut backers = HashMap::new();
                    backers.insert(backer, I512::from_u64(1000));
                    let mut del_map = HashMap::new();
                    del_map.insert(
                        TERMS_PILLAR_NAME.to_owned(),
                        PillarDelegationDetail {
                            delegation: PillarDelegation {
                                name: TERMS_PILLAR_NAME.to_owned(),
                                producing: owner,
                                weight: I512::from_u64(1000),
                            },
                            backers,
                        },
                    );
                    state.pillar_delegations.insert(e, del_map);
                }
            }

            Self {
                h,
                dp_enforced: true,
            }
        }

        fn set_terms_enforced(&mut self, enforced: bool) {
            self.h.set_terms_enforced(enforced);
        }

        fn update(
            &mut self,
            unix: i64,
            reward_addr: Address,
            give_block: u8,
            give_delegate: u8,
        ) -> ExecResult<()> {
            let owner = terms_test_address(1);
            self.h.set_time(unix);
            let method = UpdatePillarMethod {
                method_name: UPDATE_PILLAR_METHOD_NAME,
            };
            let blk = AccountBlock {
                address: owner,
                to_address: PILLAR_CONTRACT,
                block_type: BLOCK_TYPE_USER_SEND,
                amount: WireInt::ZERO,
                token_standard: ZNN_TOKEN_STANDARD,
                data: ABI_PILLARS.pack_method_panic(
                    UPDATE_PILLAR_METHOD_NAME,
                    &[
                        AbiValue::from(&GoString::from(TERMS_PILLAR_NAME)),
                        owner.into(),
                        reward_addr.into(),
                        give_block.into(),
                        give_delegate.into(),
                    ],
                ),
                ..Default::default()
            };
            method.receive_block(&mut self.h.ctx, &blk)?;
            Ok(())
        }

        fn must_update(&mut self, unix: i64, give_block: u8, give_delegate: u8) {
            self.update(unix, terms_test_address(2), give_block, give_delegate)
                .unwrap();
        }

        fn settle(&mut self, unix: i64, want_last: i64) {
            self.h.set_time(unix);
            update_pillar_rewards(&mut self.h.ctx).unwrap();
            let last = definition::get_last_epoch_update(&self.h.ctx.storage()).unwrap();
            assert_eq!(last.last_epoch, want_last);
        }

        fn expect_epoch(&self, epoch: u64, give_block: u8, give_delegate: u8) {
            let reward_addr = terms_test_address(2);
            let backer = terms_test_address(3);
            let storage = self.h.ctx.storage();

            let history = definition::get_pillar_epoch_history_list(&storage, epoch).unwrap();
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].name.as_bytes(), TERMS_PILLAR_NAME.as_bytes());
            assert_eq!(history[0].give_block_reward_percentage, give_block);
            assert_eq!(history[0].give_delegate_reward_percentage, give_delegate);

            let (want_del, want_pillar, total) = expected_split(epoch, give_block, give_delegate);
            let delegator =
                definition::get_reward_deposit_history(&storage, epoch, &backer).unwrap();
            let pillar =
                definition::get_reward_deposit_history(&storage, epoch, &reward_addr).unwrap();
            assert_eq!(delegator.znn, want_del);
            assert_eq!(pillar.znn, want_pillar);
            assert_eq!(delegator.znn.checked_add(pillar.znn).unwrap(), total);
            assert!(delegator.qsr.is_zero() && pillar.qsr.is_zero());
        }

        fn expect_deposits(&self, splits: &HashMap<u64, (u8, u8)>) {
            let reward_addr = terms_test_address(2);
            let backer = terms_test_address(3);
            let mut want_del = I512::ZERO;
            let mut want_pillar = I512::ZERO;
            for (&epoch, &(gb, gd)) in splits {
                let (d, p, _) = expected_split(epoch, gb, gd);
                want_del = want_del.checked_add(d).unwrap();
                want_pillar = want_pillar.checked_add(p).unwrap();
            }
            let delegator = definition::get_reward_deposit(&self.h.ctx.storage(), &backer).unwrap();
            let pillar =
                definition::get_reward_deposit(&self.h.ctx.storage(), &reward_addr).unwrap();
            assert_eq!(delegator.znn, want_del);
            assert_eq!(pillar.znn, want_pillar);
        }

        fn expect_terms(&self, want: &[(u64, u8, u8)]) {
            let list =
                definition::get_pillar_epoch_terms_list(&self.h.ctx.storage(), TERMS_PILLAR_NAME)
                    .unwrap();
            let got: Vec<(u64, u8, u8)> = list
                .iter()
                .map(|r| {
                    (
                        r.effective_epoch,
                        r.give_block_reward_percentage,
                        r.give_delegate_reward_percentage,
                    )
                })
                .collect();
            assert_eq!(got, want);
        }
    }

    fn epoch_rewards(epoch: u64) -> (I512, I512) {
        let (del_per_mom, block_per_mom) = pillar_reward_per_momentum(epoch);
        (
            I512::from_uint(block_per_mom.widen::<8>().checked_mul_u64(10).unwrap()),
            I512::from_uint(del_per_mom.widen::<8>().checked_mul_u64(10).unwrap()),
        )
    }

    fn expected_split(epoch: u64, give_block: u8, give_delegate: u8) -> (I512, I512, I512) {
        let (block, delegation) = epoch_rewards(epoch);
        let total = block.checked_add(delegation).unwrap();
        let delegator = block
            .checked_mul(I512::from_u64(u64::from(give_block)))
            .unwrap()
            .checked_add(
                delegation
                    .checked_mul(I512::from_u64(u64::from(give_delegate)))
                    .unwrap(),
            )
            .unwrap()
            .trunc_div(I512::from_u64(100))
            .unwrap();
        let pillar = total.checked_sub(delegator).unwrap();
        (delegator, pillar, total)
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_ExactCredits`.
    #[test]
    fn epoch_reward_terms_exact_credits() {
        let (block, delegation) = epoch_rewards(1);
        assert_eq!(block.to_string(), "833333330");
        assert_eq!(delegation.to_string(), "400000000");

        let mut h = TermsHarness::new(true, 0, 100, 2);
        h.must_update(1, 40, 25);
        h.settle(settle_time(2), 2);

        let storage = h.h.ctx.storage();
        let backer = terms_test_address(3);
        let reward_addr = terms_test_address(2);
        assert_eq!(
            definition::get_reward_deposit_history(&storage, 1, &backer)
                .unwrap()
                .znn
                .to_string(),
            "400000000"
        );
        assert_eq!(
            definition::get_reward_deposit_history(&storage, 1, &reward_addr)
                .unwrap()
                .znn
                .to_string(),
            "833333330"
        );
        assert_eq!(
            definition::get_reward_deposit_history(&storage, 2, &backer)
                .unwrap()
                .znn
                .to_string(),
            "433333332"
        );
        assert_eq!(
            definition::get_reward_deposit_history(&storage, 2, &reward_addr)
                .unwrap()
                .znn
                .to_string(),
            "799999998"
        );
        assert_eq!(
            definition::get_reward_deposit(&storage, &backer)
                .unwrap()
                .znn
                .to_string(),
            "833333332"
        );
        assert_eq!(
            definition::get_reward_deposit(&storage, &reward_addr)
                .unwrap()
                .znn
                .to_string(),
            "1633333328"
        );
        h.expect_epoch(1, 0, 100);
        h.expect_epoch(2, 40, 25);
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_ChangeAfterEpochEndDoesNotReachIt`.
    #[test]
    fn epoch_reward_terms_change_after_epoch_end_does_not_reach_it() {
        for (terms_enforced, want) in [(true, (0u8, 100u8)), (false, (0u8, 0u8))] {
            let mut h = TermsHarness::new(terms_enforced, 0, 100, 3);
            h.must_update(10, 0, 0);
            h.settle(settle_time(3), 3);

            let mut splits = HashMap::new();
            for e in 1..=3 {
                h.expect_epoch(e, want.0, want.1);
                splits.insert(e, want);
            }
            h.expect_deposits(&splits);
            if terms_enforced {
                h.expect_terms(&[(0, 0, 100), (11, 0, 0)]);
            } else {
                h.expect_terms(&[]);
            }
        }
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_ChangeTakesEffectNextEpoch`.
    #[test]
    fn epoch_reward_terms_change_takes_effect_next_epoch() {
        let mut h = TermsHarness::new(true, 0, 100, 6);
        h.must_update(2, 40, 100);
        h.must_update(4, 90, 90);
        h.must_update(4, 40, 25);
        h.expect_terms(&[(0, 0, 100), (3, 40, 100), (5, 40, 25)]);

        h.settle(settle_time(6), 6);
        let want: HashMap<u64, (u8, u8)> = HashMap::from([
            (1, (0, 100)),
            (2, (0, 100)),
            (3, (40, 100)),
            (4, (40, 100)),
            (5, (40, 25)),
            (6, (40, 25)),
        ]);
        for (&e, &(gb, gd)) in &want {
            h.expect_epoch(e, gb, gd);
        }
        h.expect_deposits(&want);
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_SeveralUnsettledEpochs`.
    #[test]
    fn epoch_reward_terms_several_unsettled_epochs() {
        let mut h = TermsHarness::new(true, 10, 10, 5);
        h.must_update(1, 20, 20);
        h.must_update(2, 30, 30);
        h.must_update(3, 40, 40);
        h.must_update(100, 100, 100);

        h.settle(settle_time(5), 5);
        let want: HashMap<u64, (u8, u8)> = HashMap::from([
            (1, (10, 10)),
            (2, (20, 20)),
            (3, (30, 30)),
            (4, (40, 40)),
            (5, (40, 40)),
        ]);
        for (&e, &(gb, gd)) in &want {
            h.expect_epoch(e, gb, gd);
        }
        h.expect_deposits(&want);
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_UnchangedPercentagesRecordNothing`.
    #[test]
    fn epoch_reward_terms_unchanged_percentages_record_nothing() {
        let mut h = TermsHarness::new(true, 25, 75, 1);
        let new_reward = terms_test_address(9);
        h.update(1, new_reward, 25, 75).unwrap();
        h.expect_terms(&[]);

        let pillar = definition::get_pillar_info(&h.h.ctx.storage(), TERMS_PILLAR_NAME).unwrap();
        assert_eq!(pillar.reward_withdraw_address, new_reward);
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_ChangeBetweenSettlementBatches`.
    #[test]
    fn epoch_reward_terms_change_between_settlement_batches() {
        let due = (MAX_REWARD_EPOCHS_PER_CALL + 5) as u64;
        for (terms_enforced, later_batch) in [(true, (0u8, 100u8)), (false, (0u8, 0u8))] {
            let mut h = TermsHarness::new(terms_enforced, 0, 100, due);
            assert!(h.dp_enforced);

            h.settle(settle_time(due), MAX_REWARD_EPOCHS_PER_CALL as i64);
            h.must_update(settle_time(due), 0, 0);
            h.settle(settle_time(due), due as i64);

            let mut want = HashMap::new();
            for e in 1..=due {
                let split = if e > MAX_REWARD_EPOCHS_PER_CALL as u64 {
                    later_batch
                } else {
                    (0, 100)
                };
                h.expect_epoch(e, split.0, split.1);
                want.insert(e, split);
            }
            h.expect_deposits(&want);
        }
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_ActivationTransition`.
    #[test]
    fn epoch_reward_terms_activation_transition() {
        let mut h = TermsHarness::new(false, 0, 100, 4);
        h.settle(settle_time(1), 1);
        h.must_update(settle_time(1), 30, 30);
        h.expect_terms(&[]);

        h.set_terms_enforced(true);
        h.settle(settle_time(2), 2);
        h.must_update(settle_time(2), 50, 50);
        h.expect_terms(&[(0, 30, 30), (settle_time(2) as u64 + 1, 50, 50)]);
        h.settle(settle_time(4), 4);

        let want: HashMap<u64, (u8, u8)> =
            HashMap::from([(1, (0, 100)), (2, (30, 30)), (3, (30, 30)), (4, (30, 30))]);
        for (&e, &(gb, gd)) in &want {
            h.expect_epoch(e, gb, gd);
        }
        h.expect_deposits(&want);
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_PruneKeepsGoverningRecord`.
    #[test]
    fn epoch_reward_terms_prune_keeps_governing_record() {
        let mut h = TermsHarness::new(true, 0, 100, 6);
        h.must_update(2, 10, 10);
        h.expect_terms(&[(0, 0, 100), (3, 10, 10)]);

        h.settle(settle_time(2), 2);
        h.expect_terms(&[(0, 0, 100), (3, 10, 10)]);
        h.settle(settle_time(4), 4);
        h.expect_terms(&[(3, 10, 10)]);

        h.must_update(settle_time(4), 20, 20);
        h.expect_terms(&[(3, 10, 10), (settle_time(4) as u64 + 1, 20, 20)]);

        h.settle(settle_time(5), 5);
        h.must_update(settle_time(5), 30, 30);
        h.expect_terms(&[
            (3, 10, 10),
            (settle_time(4) as u64 + 1, 20, 20),
            (settle_time(5) as u64 + 1, 30, 30),
        ]);

        h.settle(settle_time(6), 6);
        let want: HashMap<u64, (u8, u8)> = HashMap::from([
            (1, (0, 100)),
            (2, (0, 100)),
            (3, (10, 10)),
            (4, (10, 10)),
            (5, (10, 10)),
            (6, (10, 10)),
        ]);
        for (&e, &(gb, gd)) in &want {
            h.expect_epoch(e, gb, gd);
        }
        h.expect_deposits(&want);
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestPillarEpochTerms_OrderAcrossByteBoundaries`.
    #[test]
    fn pillar_epoch_terms_order_across_byte_boundaries() {
        let epochs = [
            65536u64,
            0,
            256,
            1u64 << 32,
            1,
            255,
            65535,
            2,
            (1u64 << 32) - 1,
        ];
        let mut base = MemKv::new();
        for (i, &e) in epochs[..4].iter().enumerate() {
            PillarEpochTerms {
                name: GoString::from(TERMS_PILLAR_NAME),
                effective_epoch: e,
                give_block_reward_percentage: i as u8,
                give_delegate_reward_percentage: (e % 101) as u8,
            }
            .save(&mut base)
            .unwrap();
        }
        PillarEpochTerms {
            name: GoString::from("other"),
            effective_epoch: 300,
            give_block_reward_percentage: 99,
            give_delegate_reward_percentage: 0,
        }
        .save(&mut base)
        .unwrap();

        let snap = KvStateSnapshot::new(base);
        let mut storage = FlatOverlay::for_nom(StateView::Snapshot(&snap));
        for (i, &e) in epochs[4..].iter().enumerate() {
            PillarEpochTerms {
                name: GoString::from(TERMS_PILLAR_NAME),
                effective_epoch: e,
                give_block_reward_percentage: (4 + i) as u8,
                give_delegate_reward_percentage: (e % 101) as u8,
            }
            .save(&mut storage)
            .unwrap();
        }

        let list = definition::get_pillar_epoch_terms_list(&storage, TERMS_PILLAR_NAME).unwrap();
        let want_order = [
            0u64,
            1,
            2,
            255,
            256,
            65535,
            65536,
            (1u64 << 32) - 1,
            1u64 << 32,
        ];
        assert_eq!(list.len(), want_order.len());
        for (i, r) in list.iter().enumerate() {
            assert_eq!(r.effective_epoch, want_order[i]);
            assert_eq!(r.name.as_bytes(), TERMS_PILLAR_NAME.as_bytes());
            assert_eq!(
                r.give_delegate_reward_percentage,
                (r.effective_epoch % 101) as u8
            );
        }

        for (epoch, governing) in [
            (0u64, 0u64),
            (1, 1),
            (3, 2),
            (254, 2),
            (255, 255),
            (256, 256),
            (257, 256),
            (65534, 256),
            (65535, 65535),
            (65536, 65536),
            (65537, 65536),
            ((1u64 << 32) - 2, 65536),
            ((1u64 << 32) - 1, (1u64 << 32) - 1),
            (1u64 << 32, 1u64 << 32),
            (u64::MAX, 1u64 << 32),
        ] {
            let idx = governing_terms_index(&list, epoch).unwrap();
            assert_eq!(list[idx].effective_epoch, governing);
        }

        let missing = definition::get_pillar_epoch_terms_list(&storage, "missing").unwrap();
        assert_eq!(governing_terms_index(&missing, 5), None);

        let mut late = MemKv::new();
        PillarEpochTerms {
            name: GoString::from(TERMS_PILLAR_NAME),
            effective_epoch: 10,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
        }
        .save(&mut late)
        .unwrap();
        let late_list = definition::get_pillar_epoch_terms_list(&late, TERMS_PILLAR_NAME).unwrap();
        assert_eq!(governing_terms_index(&late_list, 9), None);
    }

    struct FailingKv {
        inner: MemKv,
        fail_put: Option<Vec<u8>>,
        fail_delete: Option<Vec<u8>>,
    }

    impl KvRead for FailingKv {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            self.inner.get(key)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            self.inner.iter_prefix(prefix)
        }
    }

    impl KvWrite for FailingKv {
        fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
            if self.fail_put.as_deref() == Some(key) {
                return Err(KvError::Io("injected storage write failure".to_owned()));
            }
            self.inner.put(key, value)
        }

        fn delete(&mut self, key: &[u8]) -> Result<(), KvError> {
            if self.fail_delete.as_deref() == Some(key) {
                return Err(KvError::Io("injected storage write failure".to_owned()));
            }
            self.inner.delete(key)
        }
    }

    struct FailingReadSnapshot {
        inner: KvStateSnapshot<MemKv>,
        fail_prefix: Vec<u8>,
    }

    impl StateSnapshot for FailingReadSnapshot {
        fn tx_id(&self) -> u64 {
            0
        }

        fn get(&self, table: TableId, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
            if key.starts_with(&self.fail_prefix) {
                return Err(StoreError::Io(io::Error::other(
                    "injected storage read failure",
                )));
            }
            self.inner.get(table, key)
        }

        fn range(
            &self,
            table: TableId,
            start: &[u8],
            end: &[u8],
        ) -> Result<StoreKvIter, StoreError> {
            if start.starts_with(&self.fail_prefix) {
                return Err(StoreError::Io(io::Error::other(
                    "injected storage read failure",
                )));
            }
            self.inner.range(table, start, end)
        }
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_WriteFailuresAreReturned`
    /// plus v2 `StateSnapshot` error propagation through `EmbeddedVmCtx` -> `ExecError::FatalStore`.
    #[test]
    fn epoch_reward_terms_write_failures_are_returned() {
        // Direct KvWrite failure propagation across all 5 PillarEpochTerms / PillarEpochHistory
        // mutation keys (maps KvError::Io -> DefinitionError::Kv -> ExecError::FatalStore).
        let baseline_term = PillarEpochTerms {
            name: GoString::from(TERMS_PILLAR_NAME),
            effective_epoch: 0,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 100,
        };
        let next_term = PillarEpochTerms {
            name: GoString::from(TERMS_PILLAR_NAME),
            effective_epoch: 3,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
        };
        let history = PillarEpochHistory {
            name: GoString::from(TERMS_PILLAR_NAME),
            epoch: 1,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 100,
            produced_block_num: 10,
            expected_block_num: 10,
            weight: I512::from_u64(1000),
        };

        // 1. baseline put failure
        let mut kv = FailingKv {
            inner: MemKv::new(),
            fail_put: Some(definition::get_pillar_epoch_terms_key(TERMS_PILLAR_NAME, 0)),
            fail_delete: None,
        };
        let err = baseline_term
            .save(&mut kv)
            .map_err(ExecError::from_dwe_def)
            .unwrap_err();
        assert!(err.is_fatal_store());
        assert!(err.to_string().contains("injected storage write failure"));

        // 2. new terms put failure
        kv.fail_put = Some(definition::get_pillar_epoch_terms_key(TERMS_PILLAR_NAME, 3));
        let err = next_term
            .save(&mut kv)
            .map_err(ExecError::from_dwe_def)
            .unwrap_err();
        assert!(err.is_fatal_store());
        assert!(err.to_string().contains("injected storage write failure"));

        // 3 & 4. prune delete failure (update and settlement paths)
        kv.fail_put = None;
        baseline_term.save(&mut kv).unwrap();
        kv.fail_delete = Some(definition::get_pillar_epoch_terms_key(TERMS_PILLAR_NAME, 0));
        let err = baseline_term
            .delete(&mut kv)
            .map_err(ExecError::from_dwe_def)
            .unwrap_err();
        assert!(err.is_fatal_store());
        assert!(err.to_string().contains("injected storage write failure"));

        // 5. epoch history put failure
        kv.fail_delete = None;
        kv.fail_put = Some(definition::get_pillar_epoch_history_entry_key(
            1,
            TERMS_PILLAR_NAME,
        ));
        let err = history
            .save(&mut kv)
            .map_err(ExecError::from_dwe_def)
            .unwrap_err();
        assert!(err.is_fatal_store());
        assert!(err.to_string().contains("injected storage write failure"));

        // 6. End-to-end EmbeddedVmCtx propagation: StateSnapshot I/O failure on PillarEpochTerms
        // scan surfaces as ExecError::FatalStore from both UpdatePillar and update_pillar_rewards.
        let owner = terms_test_address(1);
        let reward_addr = terms_test_address(2);
        let mut base = MemKv::new();
        {
            let mut prefixed =
                zenon_common::storage::PrefixedKv::new(&mut base, STORAGE_KEY_PREFIX.to_vec());
            PillarInfo {
                name: GoString::from(TERMS_PILLAR_NAME),
                block_producing_address: owner,
                reward_withdraw_address: reward_addr,
                stake_address: owner,
                amount: I512::from_uint(PILLAR_STAKE_AMOUNT.widen::<8>()),
                registration_time: 0,
                revoke_time: 0,
                give_block_reward_percentage: 0,
                give_delegate_reward_percentage: 100,
                pillar_type: NORMAL_PILLAR_TYPE,
            }
            .save(&mut prefixed)
            .unwrap();
            LastEpochUpdate { last_epoch: 0 }
                .save(&mut prefixed)
                .unwrap();
        }
        let mut fail_prefix = STORAGE_KEY_PREFIX.to_vec();
        fail_prefix.extend_from_slice(&definition::get_pillar_epoch_terms_prefix_key(
            TERMS_PILLAR_NAME,
        ));
        let snap = Arc::new(FailingReadSnapshot {
            inner: KvStateSnapshot::new(base),
            fail_prefix,
        });
        let params = Arc::new(ProtocolParams::alphanet());
        let mom_kv = SharedMemKv::new();
        mom_kv.set_frontier_momentum(100, 10, 2);
        let mom_store = MomentumStore::with_params(
            None,
            Arc::new(mom_kv) as Arc<dyn KvRead + Send + Sync>,
            Arc::clone(&params),
        );
        let spork_cache = SharedSporkCache::from_flags(
            SporkFlags(SporkFlags::HTLC | SporkFlags::DYNAMIC_PLASMA),
            &params,
        );
        spork_cache.set_spork(params.spork_ids.epoch_reward_terms.spork_id, true);
        let mut ctx = EmbeddedVmCtx::new(
            PILLAR_CONTRACT,
            FlatOverlay::for_nom(StateView::Snapshot(snap.as_ref())),
            mom_store,
            Arc::new(spork_cache),
            Arc::new(SharedPillarReader::new(true)),
            params,
        );
        let blk = AccountBlock {
            address: owner,
            to_address: PILLAR_CONTRACT,
            block_type: BLOCK_TYPE_USER_SEND,
            amount: WireInt::ZERO,
            token_standard: ZNN_TOKEN_STANDARD,
            data: ABI_PILLARS.pack_method_panic(
                UPDATE_PILLAR_METHOD_NAME,
                &[
                    AbiValue::from(&GoString::from(TERMS_PILLAR_NAME)),
                    owner.into(),
                    reward_addr.into(),
                    10u8.into(),
                    10u8.into(),
                ],
            ),
            ..Default::default()
        };
        let err = UpdatePillarMethod {
            method_name: UPDATE_PILLAR_METHOD_NAME,
        }
        .receive_block(&mut ctx, &blk)
        .unwrap_err();
        assert!(err.is_fatal_store());
        assert!(err.to_string().contains("injected storage read failure"));
    }

    fn seed_bound_pillar(h: &mut GroupBTestHarness, epochs_to_make_due: usize) {
        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        PillarInfo {
            name: GoString::from("testpillar"),
            block_producing_address: addr,
            reward_withdraw_address: addr,
            stake_address: addr,
            amount: I512::from_u64(100),
            registration_time: 0,
            revoke_time: 0,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
            pillar_type: ANY_PILLAR_TYPE,
        }
        .save(&mut h.ctx.storage_mut())
        .unwrap();

        let mut state = h.pillar_reader.state.lock();
        for e in 1..=epochs_to_make_due as u64 {
            let mut pillars = HashMap::new();
            pillars.insert(
                "testpillar".to_owned(),
                EpochPillarStats {
                    epoch: 0,
                    block_num: 1,
                    expected_block_num: 1,
                    weight: I512::from_u64(100),
                    name: "testpillar".to_owned(),
                },
            );
            state.epoch_stats_map.insert(
                e,
                EpochStats {
                    epoch: e,
                    pillars,
                    total_weight: I512::from_u64(100),
                    total_blocks: 1,
                },
            );
            let mut del_map = HashMap::new();
            del_map.insert(
                "testpillar".to_owned(),
                PillarDelegationDetail {
                    delegation: PillarDelegation {
                        name: "testpillar".to_owned(),
                        producing: addr,
                        weight: I512::from_u64(100),
                    },
                    backers: HashMap::new(),
                },
            );
            state.pillar_delegations.insert(e, del_map);
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdatePillarRewardsCappedAtMaxRewardEpochsPerCall`.
    #[test]
    fn update_pillar_rewards_capped_at_max_reward_epochs_per_call() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 5;
        let mut h = new_pillar_harness(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_bound_pillar(&mut h, epochs_to_make_due);

        update_pillar_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            MAX_REWARD_EPOCHS_PER_CALL as i64
        );

        update_pillar_rewards(&mut h.ctx).unwrap();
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
            assert!(hist.qsr.is_zero());
            history_before.insert(epoch, hist);
        }

        update_pillar_rewards(&mut h.ctx).unwrap();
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

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdatePillarRewardsCapDoesNotSkipEpoch`.
    #[test]
    fn update_pillar_rewards_cap_does_not_skip_epoch() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL;
        let mut h = new_pillar_harness(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_bound_pillar(&mut h, epochs_to_make_due);

        update_pillar_rewards(&mut h.ctx).unwrap();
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
            assert!(hist.qsr.is_zero());
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdatePillarRewardsUncappedBeforeSpork`.
    #[test]
    fn update_pillar_rewards_uncapped_before_spork() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 20;
        let mut h = new_pillar_harness(epochs_to_make_due as i64 + 1 + 3600, false);
        LastEpochUpdate { last_epoch: 0 }
            .save(&mut h.ctx.storage_mut())
            .unwrap();
        seed_bound_pillar(&mut h, epochs_to_make_due);

        update_pillar_rewards(&mut h.ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&h.ctx.storage())
                .unwrap()
                .last_epoch,
            epochs_to_make_due as i64
        );
    }

    #[test]
    fn pillar_register_legacy_delegate_undelegate_and_revoke() {
        let reg = RegisterMethod {
            method_name: REGISTER_METHOD_NAME,
        };
        let legacy_reg = LegacyRegisterMethod {
            method_name: LEGACY_REGISTER_METHOD_NAME,
        };
        let del = DelegateMethod {
            method_name: DELEGATE_METHOD_NAME,
        };
        let undel = UndelegateMethod {
            method_name: UNDELEGATE_METHOD_NAME,
        };
        let rev = RevokeMethod {
            method_name: REVOKE_METHOD_NAME,
        };

        let owner = terms_test_address(1);
        let prod = terms_test_address(2);
        let rew = terms_test_address(3);
        let backer = terms_test_address(4);

        let mut h = new_pillar_harness(1_000, true);
        let lock = h.ctx.params().pillar_epoch_lock_time;

        // Invalid pillar names rejected.
        for bad_name in [
            "",
            "-bad",
            "bad-",
            "bad..name",
            "bad name",
            "a".repeat(41).as_str(),
        ] {
            assert!(check_pillar_name_static(&GoString::from(bad_name))
                .unwrap_err()
                .is_vm_error(VmError::InvalidName));
        }
        assert!(check_pillar_name_static(&GoString::from("TEST-pillar.wewe_1")).is_ok());

        // Deposit 150,000 QSR and register normal pillar.
        QsrDeposit {
            address: owner,
            qsr: I512::from_uint(PILLAR_QSR_STAKE_BASE_AMOUNT.widen::<8>()),
        }
        .save(&mut h.ctx.storage_mut())
        .unwrap();
        let reg_blk = AccountBlock {
            address: owner,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u256(PILLAR_STAKE_AMOUNT),
            data: RegisterParam {
                name: GoString::from("Pillar-1"),
                producer_address: prod,
                reward_address: rew,
                give_block_reward_percentage: 10,
                give_delegate_reward_percentage: 90,
            }
            .pack(REGISTER_METHOD_NAME)
            .unwrap(),
            ..Default::default()
        };
        let burns = reg.receive_block(&mut h.ctx, &reg_blk).unwrap();
        assert_eq!(burns.len(), 1);
        assert_eq!(burns[0].to_address, TOKEN_CONTRACT);
        assert_eq!(burns[0].token_standard, QSR_TOKEN_STANDARD);
        assert_eq!(
            burns[0].amount,
            WireInt::from_u256(PILLAR_QSR_STAKE_BASE_AMOUNT)
        );

        // Next normal pillar QSR cost increased by 10,000 QSR.
        assert_eq!(
            get_qsr_cost_for_next_pillar(&h.ctx).unwrap(),
            PILLAR_QSR_STAKE_BASE_AMOUNT
                .checked_add(PILLAR_QSR_STAKE_INCREASE_AMOUNT)
                .unwrap()
        );

        // Delegate & undelegate.
        let del_blk = AccountBlock {
            address: backer,
            amount: WireInt::ZERO,
            data: ABI_PILLARS.pack_method_panic(
                DELEGATE_METHOD_NAME,
                &[AbiValue::from(&GoString::from("Pillar-1"))],
            ),
            ..Default::default()
        };
        del.receive_block(&mut h.ctx, &del_blk).unwrap();
        assert_eq!(
            definition::get_delegation_info(&h.ctx.storage(), backer)
                .unwrap()
                .name
                .as_bytes(),
            b"Pillar-1"
        );

        let undel_blk = AccountBlock {
            address: backer,
            amount: WireInt::ZERO,
            data: ABI_PILLARS.pack_method_panic(UNDELEGATE_METHOD_NAME, &[]),
            ..Default::default()
        };
        undel.receive_block(&mut h.ctx, &undel_blk).unwrap();
        assert!(undel
            .receive_block(&mut h.ctx, &undel_blk)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));

        // Legacy pillar registration with real secp256k1 signature + slot decrement.
        let mut secret = [0u8; 32];
        secret[31] = 42;
        let pub_bytes = secp256k1_pubkey_uncompressed(&secret).unwrap();
        let pub_b64 = encode_base64_std(&pub_bytes);
        let digest = get_legacy_pillar_swap_message(&pub_b64, backer);
        let sig65 = secp256k1_sign_prehash_recoverable(&secret, &digest).unwrap();
        let mut old_sig = [0u8; 65];
        old_sig[0] = sig65[64].wrapping_add(31);
        old_sig[1..65].copy_from_slice(&sig65[..64]);
        let sig_b64 = encode_base64_std(&old_sig);

        let key_id_hash = pub_key_to_key_id_hash(&pub_bytes);
        LegacyPillarEntry {
            pillar_count: 1,
            key_id_hash,
        }
        .save(&mut h.ctx.storage_mut())
        .unwrap();
        QsrDeposit {
            address: backer,
            qsr: I512::from_uint(PILLAR_QSR_STAKE_BASE_AMOUNT.widen::<8>()),
        }
        .save(&mut h.ctx.storage_mut())
        .unwrap();

        let legacy_blk = AccountBlock {
            address: backer,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: WireInt::from_u256(PILLAR_STAKE_AMOUNT),
            data: LegacyRegisterParam {
                register: RegisterParam {
                    name: GoString::from("Legacy-1"),
                    producer_address: terms_test_address(5),
                    reward_address: backer,
                    give_block_reward_percentage: 0,
                    give_delegate_reward_percentage: 100,
                },
                public_key: GoString::from(pub_b64),
                signature: GoString::from(sig_b64),
            }
            .pack()
            .unwrap(),
            ..Default::default()
        };
        let legacy_burns = legacy_reg.receive_block(&mut h.ctx, &legacy_blk).unwrap();
        assert_eq!(legacy_burns.len(), 1);
        assert_eq!(
            legacy_burns[0].amount,
            WireInt::from_u256(PILLAR_QSR_STAKE_BASE_AMOUNT)
        );
        assert!(matches!(
            definition::get_legacy_pillar_entry(&h.ctx.storage(), key_id_hash),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));

        // Revoke Pillar-1 inside revoke window.
        let rev_blk = AccountBlock {
            address: owner,
            amount: WireInt::ZERO,
            data: ABI_PILLARS.pack_method_panic(
                REVOKE_METHOD_NAME,
                &[AbiValue::from(&GoString::from("Pillar-1"))],
            ),
            ..Default::default()
        };
        assert!(rev
            .receive_block(&mut h.ctx, &rev_blk)
            .unwrap_err()
            .is_vm_error(VmError::RevokeNotDue));

        h.set_time(1_000 + lock);
        let refunds = rev.receive_block(&mut h.ctx, &rev_blk).unwrap();
        assert_eq!(refunds.len(), 1);
        assert_eq!(refunds[0].to_address, owner);
        assert_eq!(refunds[0].amount, WireInt::from_u256(PILLAR_STAKE_AMOUNT));

        // Delegating to revoked pillar fails with NotActive.
        assert!(del
            .receive_block(&mut h.ctx, &del_blk)
            .unwrap_err()
            .is_vm_error(VmError::NotActive));
    }

    /// The history shows the statistics as they are, also for a pillar no slot was given to
    /// (`settlePillarEpoch`, go-zenon-v1 `pillar/update.go`).
    #[test]
    fn a_pillar_without_an_expected_block_keeps_its_statistics() {
        let stats = EpochStats {
            epoch: 0,
            pillars: HashMap::from([(
                "P1".to_owned(),
                EpochPillarStats {
                    epoch: 0,
                    block_num: 7,
                    expected_block_num: 0,
                    weight: I512::from_u64(400),
                    name: "P1".to_owned(),
                },
            )]),
            total_weight: I512::from_u64(500),
            total_blocks: 7,
        };
        let reward =
            compute_pillar_reward_for_epoch(&stats, "P1", &ProtocolParams::default()).unwrap();
        assert_eq!(
            (reward.produced_block_num, reward.expected_block_num),
            (7, 0)
        );
        assert_eq!(reward.weight, I512::from_u64(400));
        assert!(reward.total_reward.is_zero());
    }
}
