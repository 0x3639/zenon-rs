//! Pillar embedded-contract implementation (`Register`, `RegisterLegacy`, `Revoke`,
//! `UpdatePillar`, `Delegate`, `Undelegate`, `Update`).
//!
//! 1:1 port of Go `vm/embedded/implementation/pillars.go` (plus `pillar_epoch_terms_test.go` and
//! the pillar cases of `epoch_reward_bound_test.go`), including:
//! - `EpochRewardTermsSpork` scheduling, pruning, and settlement (`PillarEpochTerms` BE keys)
//! - `PillarEpochHistory` (LE epoch keys)
//! - Legacy secp256k1 swap signature verification & key-id derivation (`RegisterLegacy`)
//! - Bend fault-injection hook `rewards-undelegate-keeps-del` strictly gated behind
//!   `#[cfg(feature = "bend-faults")]`.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use num_bigint::{BigInt, Sign};
use num_traits::Zero;
use regex::Regex;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    pillar_reward_per_momentum_for_params, PlasmaTable, VmError, PILLAR_NAME_LENGTH_MAX,
    PILLAR_QSR_STAKE_BASE_AMOUNT, PILLAR_QSR_STAKE_INCREASE_AMOUNT, PILLAR_STAKE_AMOUNT,
};
use zenon_abi::definition::{
    self, DefinitionError, DelegationInfo, LegacyRegisterParam, PillarEpochHistory,
    PillarEpochTerms, PillarInfo, ProducingPillar, RegisterParam, RewardDeposit, ABI_PILLARS,
    ABI_TOKEN, ANY_PILLAR_TYPE, BURN_METHOD_NAME, LEGACY_PILLAR_TYPE, NORMAL_PILLAR_TYPE,
};
use zenon_abi::GoString;
use zenon_common::crypto::{
    decode_base64_go_std, hash160, hash_sha256_bytes, secp256k1_recover_pubkey,
};
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{
    Address, Hash, PILLAR_CONTRACT, QSR_TOKEN_STANDARD, TOKEN_CONTRACT, ZNN_TOKEN_STANDARD,
};
use zenon_consensus::EpochStats;
use zenon_nom::{AccountBlock, Momentum as NomMomentum, BLOCK_TYPE_CONTRACT_SEND};

use crate::bend_faults;
use crate::embedded::implementation::common::{
    add_reward, check_and_consume_qsr, check_and_perform_update, check_and_perform_update_epoch,
};
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

const SWAP_HASH_HEADER: &str = "Zenon secp256k1 signature:";
const SWAP_LEGACY_PILLAR_MESSAGE: &str = "ZNN swap retrieve legacy pillar";

static PILLAR_NAME_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A([a-zA-Z0-9]+[-._]?)*[a-zA-Z0-9]\z").expect("valid pillar name regex")
});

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
) -> VmResult<()> {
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
pub fn check_pillar_name_static(name: &GoString) -> VmResult<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > PILLAR_NAME_LENGTH_MAX {
        return Err(VmError::InvalidName.into());
    }
    let Ok(s) = std::str::from_utf8(bytes) else {
        return Err(VmError::InvalidName.into());
    };
    if !PILLAR_NAME_REGEX.is_match(s) {
        return Err(VmError::InvalidName.into());
    }
    Ok(())
}

/// Returns `Ok(())` if `producing` is unused or previously belonged to `name`.
fn check_available_producing_address(
    context: &dyn AccountVmContext,
    producing: Address,
    name: &GoString,
) -> VmResult<()> {
    let storage = context.storage();
    let prod_name = match definition::get_producing_pillar_name(&*storage, producing) {
        Ok(p) => p,
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => return Ok(()),
        Err(err) => deal_with_err(Err(err)),
    };

    if prod_name.name == *name {
        Ok(())
    } else {
        Err(VmError::NotUnique.into())
    }
}

fn check_pillar_percentages(param: &RegisterParam) -> VmResult<()> {
    if param.give_block_reward_percentage > 100 || param.give_delegate_reward_percentage > 100 {
        return Err(VmError::ForbiddenParam.into());
    }
    Ok(())
}

fn check_and_register_pillar(
    context: &dyn AccountVmContext,
    param: &RegisterParam,
    owner_address: Address,
    pillar_type: u8,
) -> VmResult<()> {
    check_pillar_name_static(&param.name)?;
    check_pillar_percentages(param)?;

    let storage = context.storage();
    match definition::get_pillar_info(&*storage, &param.name) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => {}
        Ok(_) => return Err(VmError::NotUnique.into()),
        Err(err) => deal_with_err(Err(err)),
    }

    check_available_producing_address(context, param.producer_address, &param.name)?;

    let momentum = deal_with_err(context.get_frontier_momentum())
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;

    let pillar = PillarInfo {
        name: param.name.clone(),
        block_producing_address: param.producer_address,
        reward_withdraw_address: param.reward_address,
        stake_address: owner_address,
        amount: PILLAR_STAKE_AMOUNT.clone(),
        registration_time: system_time_to_unix_secs(momentum.timestamp_time()),
        revoke_time: 0,
        give_block_reward_percentage: param.give_block_reward_percentage,
        give_delegate_reward_percentage: param.give_delegate_reward_percentage,
        pillar_type,
    };
    deal_with_err(pillar.save(&*storage));

    let producing = ProducingPillar {
        producing: param.producer_address,
        name: param.name.clone(),
    };
    deal_with_err(producing.save(&*storage));
    Ok(())
}

/// Returns `PILLAR_QSR_STAKE_BASE_AMOUNT + PILLAR_QSR_STAKE_INCREASE_AMOUNT * len(active normal pillars)`
/// (`implementation.GetQsrCostForNextPillar`).
pub fn get_qsr_cost_for_next_pillar(context: &dyn AccountVmContext) -> VmResult<BigInt> {
    let pillars_list = definition::get_pillars_list(&*context.storage(), true, NORMAL_PILLAR_TYPE)?;
    let num_pillars = pillars_list.len();
    Ok(&*PILLAR_QSR_STAKE_BASE_AMOUNT
        + (&*PILLAR_QSR_STAKE_INCREASE_AMOUNT * BigInt::from(num_pillars)))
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        // Include burn transaction.
        Ok(plasma_table.embedded_simple.saturating_mul(2))
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = RegisterParam::unpack(self.method_name, &block.data)
            .map_err(|_| VmError::UnpackError)?;

        check_pillar_name_static(&param.name)?;
        check_pillar_percentages(&param)?;

        if block.token_standard != ZNN_TOKEN_STANDARD || block.amount != *PILLAR_STAKE_AMOUNT {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = param.pack(self.method_name)?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let param = deal_with_err(RegisterParam::unpack(self.method_name, &send_block.data));
        let required_pillar_qsr_amount = deal_with_err(get_qsr_cost_for_next_pillar(context));

        check_and_register_pillar(context, &param, send_block.address, NORMAL_PILLAR_TYPE)?;
        check_and_consume_qsr(context, send_block.address, &required_pillar_qsr_amount)?;

        Ok(vec![AccountBlock {
            address: PILLAR_CONTRACT,
            to_address: TOKEN_CONTRACT,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: required_pillar_qsr_amount,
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        // Include burn transaction.
        Ok(plasma_table.embedded_simple.saturating_mul(2))
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = LegacyRegisterParam::unpack(&block.data).map_err(|_| VmError::UnpackError)?;

        check_pillar_name_static(&param.register.name)?;
        check_pillar_percentages(&param.register)?;
        check_legacy_pillar_swap_signature(block.address, &param.public_key, &param.signature)?;

        if block.token_standard != ZNN_TOKEN_STANDARD || block.amount != *PILLAR_STAKE_AMOUNT {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = param.pack()?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let param = deal_with_err(LegacyRegisterParam::unpack(&send_block.data));

        let pub_key_str = std::str::from_utf8(param.public_key.as_bytes())
            .map_err(|_| VmError::InvalidB64Decode)?;
        let public_key =
            decode_base64_go_std(pub_key_str).map_err(|_| VmError::InvalidB64Decode)?;
        if public_key.len() != 65 {
            return Err(VmError::InvalidB64Decode.into());
        }

        let storage = context.storage();
        let mut legacy_entry = match definition::get_legacy_pillar_entry(
            &*storage,
            pub_key_to_key_id_hash(&public_key),
        ) {
            Ok(entry) => entry,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::NotEnoughSlots.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        legacy_entry.pillar_count = legacy_entry.pillar_count.saturating_sub(1);
        if legacy_entry.pillar_count == 0 {
            deal_with_err(legacy_entry.delete(&*storage));
        } else {
            deal_with_err(legacy_entry.save(&*storage));
        }

        let required_pillar_qsr_amount = PILLAR_QSR_STAKE_BASE_AMOUNT.clone();

        check_and_register_pillar(
            context,
            &param.register,
            send_block.address,
            LEGACY_PILLAR_TYPE,
        )?;
        check_and_consume_qsr(context, send_block.address, &required_pillar_qsr_amount)?;

        Ok(vec![AccountBlock {
            address: PILLAR_CONTRACT,
            to_address: TOKEN_CONTRACT,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: required_pillar_qsr_amount,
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
    fn unpack(&self, data: &[u8]) -> VmResult<GoString> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let name = self.unpack(&block.data)?;
        check_pillar_name_static(&name)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_PILLARS.pack_method(self.method_name, &[AbiValue::from(&name)])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let name = deal_with_err(self.unpack(&send_block.data));
        let storage = context.storage();
        let mut pillar = match definition::get_pillar_info(&*storage, &name) {
            Ok(p) => p,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        if !pillar.is_active() {
            return Err(VmError::NotActive.into());
        }
        if pillar.stake_address != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let (status, _) = pillar_get_revoke_status(&pillar, &momentum, context.params());
        if !status {
            return Err(VmError::RevokeNotDue.into());
        }

        pillar.revoke_time = system_time_to_unix_secs(momentum.timestamp_time());
        pillar.amount = BigInt::ZERO;
        deal_with_err(pillar.save(&*storage));

        Ok(vec![AccountBlock {
            address: PILLAR_CONTRACT,
            to_address: pillar.stake_address,
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: PILLAR_STAKE_AMOUNT.clone(),
            token_standard: ZNN_TOKEN_STANDARD,
            data: Vec::new(),
            ..Default::default()
        }])
    }
}

#[derive(Debug, Clone)]
struct PillarEpochReward {
    delegation_reward: BigInt,
    block_reward: BigInt,
    total_reward: BigInt,
    produced_block_num: i32,
    expected_block_num: i32,
    weight: BigInt,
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
    context: &dyn AccountVmContext,
    terms_enforced: bool,
    pillar: &PillarInfo,
    epoch: u64,
) -> VmResult<RewardSplit> {
    let split = RewardSplit {
        give_block: pillar.give_block_reward_percentage,
        give_delegate: pillar.give_delegate_reward_percentage,
    };
    if !terms_enforced {
        return Ok(split);
    }
    let storage = context.storage();
    let records = definition::get_pillar_epoch_terms_list(&*storage, &pillar.name)?;
    let Some(governing) = governing_terms_index(&records, epoch) else {
        return Ok(split);
    };
    for rec in &records[..governing] {
        rec.delete(&*storage)?;
    }
    Ok(RewardSplit {
        give_block: records[governing].give_block_reward_percentage,
        give_delegate: records[governing].give_delegate_reward_percentage,
    })
}

fn compute_detailed_pillar_reward(context: &dyn AccountVmContext, epoch: u64) -> VmResult<()> {
    let pillar_reward = compute_pillars_reward_for_epoch(context, epoch)?;

    let storage = context.storage();
    let mut to_give: HashMap<String, BigInt> = HashMap::new();
    let pillar_infos = definition::get_pillars_list(&*storage, false, ANY_PILLAR_TYPE)?;

    let terms_enforced = context.is_epoch_reward_terms_spork_enforced();
    let mut splits: HashMap<String, RewardSplit> = HashMap::with_capacity(pillar_infos.len());

    // Record pillar percentages in DB for historic reasons.
    for pillar in &pillar_infos {
        let name_str = String::from_utf8_lossy(pillar.name.as_bytes()).into_owned();
        let Some(reward) = pillar_reward.get(&name_str) else {
            // Pillar registered in later epochs.
            continue;
        };

        let split = epoch_reward_split(context, terms_enforced, pillar, epoch)?;
        splits.insert(name_str, split);

        PillarEpochHistory {
            name: pillar.name.clone(),
            epoch,
            give_block_reward_percentage: split.give_block,
            give_delegate_reward_percentage: split.give_delegate,
            produced_block_num: reward.produced_block_num,
            expected_block_num: reward.expected_block_num,
            weight: reward.weight.clone(),
        }
        .save(&*storage)?;
    }

    let big_100 = BigInt::from(100);
    for pillar in &pillar_infos {
        let name_str = String::from_utf8_lossy(pillar.name.as_bytes()).into_owned();
        let Some(reward) = pillar_reward.get(&name_str) else {
            // Pillar registered in later epochs.
            continue;
        };

        let split = splits[&name_str];
        // toGive = (split.giveBlock * reward.BlockReward + split.giveDelegate * reward.DelegationReward) / 100
        let mut to_give_n = BigInt::from(split.give_block) * &reward.block_reward
            + BigInt::from(split.give_delegate) * &reward.delegation_reward;
        to_give_n /= &big_100;

        // Rewards to pillar: total - toGive.
        add_reward(
            context,
            epoch,
            &RewardDeposit {
                address: pillar.reward_withdraw_address,
                znn: &reward.total_reward - &to_give_n,
                qsr: BigInt::ZERO,
            },
        );
        to_give.insert(name_str, to_give_n);
    }

    if to_give.len() != pillar_reward.len() {
        return Err(VmExecError::Other(format!(
            "some pillar rewards were not distributed. toGive {} all {} registered pillars {}",
            to_give.len(),
            pillar_reward.len(),
            pillar_infos.len()
        )));
    }

    // Add rewards to backers (iterate deterministically by pillar name & backer address).
    let details = deal_with_err(context.get_pillar_delegations_by_epoch(epoch));
    let ordered_details: BTreeMap<_, _> = details.into_iter().collect();
    for pillar_detail in ordered_details.values() {
        let Some(to_backers) = to_give.get(&pillar_detail.delegation.name) else {
            return Err(VmExecError::Other(format!(
                "can't find amount to backers for pillar {}",
                pillar_detail.delegation.name
            )));
        };

        let mut backers_amount = BigInt::ZERO;
        for amount in pillar_detail.backers.values() {
            backers_amount += amount;
        }

        // No weight: all rewards go to pillar reward address.
        if backers_amount.is_zero() {
            for pillar in &pillar_infos {
                if pillar.name.as_bytes() == pillar_detail.delegation.name.as_bytes() {
                    add_reward(
                        context,
                        epoch,
                        &RewardDeposit {
                            address: pillar.reward_withdraw_address,
                            znn: to_backers.clone(),
                            qsr: BigInt::ZERO,
                        },
                    );
                    break;
                }
            }
            continue;
        }

        // Distribute proportionally to backers.
        let ordered_backers: BTreeMap<_, _> = pillar_detail.backers.iter().collect();
        for (&address, amount) in ordered_backers {
            let to_backer = (to_backers * amount) / &backers_amount;
            add_reward(
                context,
                epoch,
                &RewardDeposit {
                    address,
                    znn: to_backer,
                    qsr: BigInt::ZERO,
                },
            );
        }
    }

    Ok(())
}

fn compute_pillars_reward_for_epoch(
    context: &dyn AccountVmContext,
    epoch: u64,
) -> VmResult<HashMap<String, PillarEpochReward>> {
    let detail_list = context
        .epoch_stats(epoch)?
        .ok_or_else(|| VmExecError::Other(format!("epoch stats missing for epoch {epoch}")))?;

    let mut pillar_names: Vec<&String> = detail_list.pillars.keys().collect();
    pillar_names.sort();

    let mut reward_map = HashMap::with_capacity(detail_list.pillars.len());
    for name in pillar_names {
        let reward = compute_pillar_reward_for_epoch(&detail_list, name, context.params());
        reward_map.insert(name.clone(), reward);
    }
    Ok(reward_map)
}

fn compute_pillar_reward_for_epoch(
    detail: &EpochStats,
    name: &str,
    params: &ProtocolParams,
) -> PillarEpochReward {
    let mut reward = PillarEpochReward {
        delegation_reward: BigInt::ZERO,
        block_reward: BigInt::ZERO,
        total_reward: BigInt::ZERO,
        produced_block_num: 0,
        expected_block_num: 0,
        weight: BigInt::ZERO,
    };
    let Some(self_detail) = detail.pillars.get(name) else {
        return reward;
    };
    reward.weight = self_detail.weight.clone();
    if self_detail.expected_block_num == 0 {
        return reward;
    }

    let total_expected_block_num: u64 = detail
        .pillars
        .values()
        .fold(0u64, |acc, d| acc.wrapping_add(d.expected_block_num));

    let (delegation_rewards_per_block, block_producing_rewards_per_block) =
        pillar_reward_per_momentum_for_params(detail.epoch, params);

    if detail.total_weight.sign() != Sign::NoSign {
        let mut del = delegation_rewards_per_block
            * BigInt::from(self_detail.block_num)
            * &self_detail.weight
            * BigInt::from(total_expected_block_num);
        del /= BigInt::from(self_detail.expected_block_num);
        del /= &detail.total_weight;
        reward.delegation_reward = del;
    }

    reward.block_reward = block_producing_rewards_per_block * BigInt::from(self_detail.block_num);
    reward.total_reward = &reward.block_reward + &reward.delegation_reward;
    reward.produced_block_num = self_detail.block_num as i32;
    reward.expected_block_num = self_detail.expected_block_num as i32;

    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "pillar",
        epoch = detail.epoch,
        pillar_name = name,
        block_reward = %reward.block_reward,
        delegation_reward = %reward.delegation_reward,
        total_weight = %detail.total_weight,
        self_weight = %self_detail.weight,
        "computed pillar-reward"
    );
    reward
}

pub(crate) fn update_pillar_rewards(context: &dyn AccountVmContext) -> VmResult<()> {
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
                    contract = "pillar",
                    epoch = last_epoch.last_epoch.saturating_add(1),
                    "invalid update - rewards not due yet"
                );
                return Ok(());
            }
            Err(err) => {
                tracing::error!(
                    target: targets::EMBEDDED,
                    contract = "pillar",
                    reason = %err,
                    "unknown panic"
                );
                return Err(err);
            }
        }
        compute_detailed_pillar_reward(context, last_epoch.last_epoch as u64)?;
    }
    if max_epochs != i32::MAX as usize {
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "pillar",
            last_settled = last_epoch.last_epoch,
            "reward update capped by MaxRewardEpochsPerCall"
        );
    }
    Ok(())
}

/// Schedules a give-percentage change to take effect from the epoch after the current frontier
/// epoch (`effective_epoch = cur_epoch + 1`), recording the baseline at epoch 0 if no terms
/// exist yet and pruning records strictly below the one governing `first_unsettled`
/// (`implementation.scheduleRewardTerms`).
fn schedule_reward_terms(
    context: &dyn AccountVmContext,
    pillar: &PillarInfo,
    param: &RegisterParam,
) -> VmResult<()> {
    let momentum = context
        .get_frontier_momentum()?
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
    let effective_epoch = context
        .epoch_ticker()
        .to_tick(momentum.timestamp_time())
        .saturating_add(1);

    let storage = context.storage();
    let last_epoch = definition::get_last_epoch_update(&*storage)?;
    // LastEpoch is -1 before any epoch has been settled.
    let first_unsettled = last_epoch.last_epoch.saturating_add(1).max(0) as u64;

    let records = definition::get_pillar_epoch_terms_list(&*storage, &pillar.name)?;
    if records.is_empty() {
        PillarEpochTerms {
            name: pillar.name.clone(),
            effective_epoch: 0,
            give_block_reward_percentage: pillar.give_block_reward_percentage,
            give_delegate_reward_percentage: pillar.give_delegate_reward_percentage,
        }
        .save(&*storage)?;
    } else if let Some(governing) = governing_terms_index(&records, first_unsettled) {
        for rec in &records[..governing] {
            rec.delete(&*storage)?;
        }
    }

    tracing::info!(
        target: targets::EMBEDDED,
        contract = "pillar",
        pillar_name = %String::from_utf8_lossy(pillar.name.as_bytes()),
        effective_epoch,
        give_block = param.give_block_reward_percentage,
        give_delegate = param.give_delegate_reward_percentage,
        "scheduling pillar reward terms"
    );

    PillarEpochTerms {
        name: pillar.name.clone(),
        effective_epoch,
        give_block_reward_percentage: param.give_block_reward_percentage,
        give_delegate_reward_percentage: param.give_delegate_reward_percentage,
    }
    .save(&*storage)?;
    Ok(())
}

/// `UpdatePillar` embedded method (`implementation.UpdatePillarMethod`): updates a pillar's
/// producing address, reward withdraw address, and reward split percentages.
#[derive(Debug, Clone, Copy)]
pub struct UpdatePillarMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdatePillarMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = RegisterParam::unpack(self.method_name, &block.data)
            .map_err(|_| VmError::UnpackError)?;

        check_pillar_name_static(&param.name)?;
        check_pillar_percentages(&param)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = param.pack(self.method_name)?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let param = deal_with_err(RegisterParam::unpack(self.method_name, &send_block.data));
        let storage = context.storage();
        let mut pillar = match definition::get_pillar_info(&*storage, &param.name) {
            Ok(p) => p,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        if pillar.stake_address != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        if !pillar.is_active() {
            return Err(VmError::NotActive.into());
        }

        if param.producer_address != pillar.block_producing_address {
            tracing::info!(
                target: targets::EMBEDDED,
                contract = "pillar",
                pillar_name = %String::from_utf8_lossy(param.name.as_bytes()),
                old_address = %pillar.block_producing_address,
                new_address = %param.producer_address,
                "Updating pillar producer address"
            );
            check_available_producing_address(context, param.producer_address, &param.name)?;

            pillar.block_producing_address = param.producer_address;
            let producing = ProducingPillar {
                producing: param.producer_address,
                name: param.name.clone(),
            };
            deal_with_err(producing.save(&*storage));
        }

        if param.reward_address != pillar.reward_withdraw_address {
            tracing::info!(
                target: targets::EMBEDDED,
                contract = "pillar",
                pillar_name = %String::from_utf8_lossy(param.name.as_bytes()),
                old_address = %pillar.reward_withdraw_address,
                new_address = %param.reward_address,
                "Updating pillar reward address"
            );
            pillar.reward_withdraw_address = param.reward_address;
        }

        let percentages_changed = param.give_block_reward_percentage
            != pillar.give_block_reward_percentage
            || param.give_delegate_reward_percentage != pillar.give_delegate_reward_percentage;
        if percentages_changed && context.is_epoch_reward_terms_spork_enforced() {
            schedule_reward_terms(context, &pillar, &param)?;
        }

        if param.give_block_reward_percentage != pillar.give_block_reward_percentage {
            tracing::info!(
                target: targets::EMBEDDED,
                contract = "pillar",
                pillar_name = %String::from_utf8_lossy(param.name.as_bytes()),
                old = pillar.give_block_reward_percentage,
                new = param.give_block_reward_percentage,
                "Updating pillar give-block-reward-percentage"
            );
            pillar.give_block_reward_percentage = param.give_block_reward_percentage;
        }

        if param.give_delegate_reward_percentage != pillar.give_delegate_reward_percentage {
            tracing::info!(
                target: targets::EMBEDDED,
                contract = "pillar",
                pillar_name = %String::from_utf8_lossy(param.name.as_bytes()),
                old = pillar.give_delegate_reward_percentage,
                new = param.give_delegate_reward_percentage,
                "Updating pillar give-delegate-reward-percentage"
            );
            pillar.give_delegate_reward_percentage = param.give_delegate_reward_percentage;
        }

        deal_with_err(pillar.save(&*storage));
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
    fn unpack(&self, data: &[u8]) -> VmResult<GoString> {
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let name = self.unpack(&block.data)?;
        check_pillar_name_static(&name)?;
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_PILLARS.pack_method(self.method_name, &[AbiValue::from(&name)])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let name = deal_with_err(self.unpack(&send_block.data));
        let storage = context.storage();
        let pillar = match definition::get_pillar_info(&*storage, &name) {
            Ok(p) => p,
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
        };

        if !pillar.is_active() {
            return Err(VmError::NotActive.into());
        }

        deal_with_err(
            DelegationInfo {
                backer: send_block.address,
                name: name.clone(),
            }
            .save(&*storage),
        );

        let momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        tracing::info!(
            target: targets::EMBEDDED,
            contract = "pillar",
            address = %send_block.address,
            pillar_name = %String::from_utf8_lossy(name.as_bytes()),
            height = momentum.height,
            "delegating to pillar"
        );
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_PILLARS
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_PILLARS.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;

        let storage = context.storage();
        match definition::get_delegation_info(&*storage, send_block.address) {
            Ok(delegation) => {
                if !bend_faults::is_fault_armed(bend_faults::REWARDS_UNDELEGATE_KEEPS_DEL) {
                    deal_with_err(delegation.delete(&*storage));
                }
                let momentum = deal_with_err(context.get_frontier_momentum())
                    .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
                tracing::info!(
                    target: targets::EMBEDDED,
                    contract = "pillar",
                    address = %send_block.address,
                    height = momentum.height,
                    "undelegating to pillar"
                );
            }
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
                return Err(VmError::DataNonExistent.into());
            }
            Err(err) => deal_with_err(Err(err)),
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
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_PILLARS
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }

        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_PILLARS.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        check_and_perform_update(context)?;
        update_pillar_rewards(context)?;
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::time::Duration;

    use k256::ecdsa::SigningKey as SecpSigningKey;
    use zenon_abi::constants::{
        pillar_reward_per_momentum, MAX_REWARD_EPOCHS_PER_CALL, REWARD_TIME_LIMIT,
    };
    use zenon_abi::definition::{
        LastEpochUpdate, LegacyPillarEntry, QsrDeposit, DELEGATE_METHOD_NAME,
        LEGACY_REGISTER_METHOD_NAME, REGISTER_METHOD_NAME, REVOKE_METHOD_NAME,
        UNDELEGATE_METHOD_NAME, UPDATE_PILLAR_METHOD_NAME,
    };
    use zenon_chain::account::new_account_store;
    use zenon_chain::store::{Account, AccountMailbox, Cache, Momentum};
    use zenon_chain::ChainError;
    use zenon_common::crypto::encode_base64_std;
    use zenon_common::db::{new_mem_db, Db, DbError, Patch, StorageIterator};
    use zenon_common::ticker::{new_ticker, Ticker};
    use zenon_common::time::unix_secs_to_system_time;
    use zenon_common::types::{
        AccountHeader, HashHeight, ImplementedSpork, PillarDelegation, PillarDelegationDetail,
        ZenonTokenStandard, EPOCH_REWARD_TERMS_SPORK, USER_ADDR_BYTE,
    };
    use zenon_consensus::{ConsensusError, EpochPillarStats, PillarReader};
    use zenon_nom::{DetailedMomentum, BLOCK_TYPE_USER_SEND};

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

    struct TestSporkCache {
        active: HashSet<Hash>,
    }

    impl Cache for TestSporkCache {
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
            Ok(self.active.contains(&spork.spork_id))
        }
        fn apply_momentum(&self, _: &DetailedMomentum, _: &Patch) -> Result<(), ChainError> {
            Ok(())
        }
        fn changes(&self) -> Result<Patch, ChainError> {
            Ok(Patch::new())
        }
    }

    struct PillarTestContext {
        account: Arc<dyn Account>,
        momentum: NomMomentum,
        dp_enforced: bool,
        active_sporks: HashSet<Hash>,
        epoch_stats_map: HashMap<u64, EpochStats>,
        pillar_delegations: HashMap<u64, HashMap<String, PillarDelegationDetail>>,
        params: Arc<ProtocolParams>,
        fail_put: Option<Vec<u8>>,
        fail_delete: Option<Vec<u8>>,
    }

    impl PillarTestContext {
        fn new(timestamp_unix: i64, dp_enforced: bool) -> Self {
            let m = NomMomentum {
                chain_identifier: 100,
                height: 10,
                timestamp_unix: timestamp_unix as u64,
                timestamp: Some(unix_secs_to_system_time(timestamp_unix)),
                ..Default::default()
            };
            Self {
                account: new_account_store(PILLAR_CONTRACT, new_mem_db()),
                momentum: m,
                dp_enforced,
                active_sporks: HashSet::new(),
                epoch_stats_map: HashMap::new(),
                pillar_delegations: HashMap::new(),
                params: Arc::new(ProtocolParams::alphanet()),
                fail_put: None,
                fail_delete: None,
            }
        }

        fn set_frontier(&mut self, unix: i64) {
            self.momentum = NomMomentum {
                chain_identifier: 100,
                height: 10,
                timestamp_unix: unix as u64,
                timestamp: Some(unix_secs_to_system_time(unix)),
                ..Default::default()
            };
        }
    }

    struct FailingDb {
        inner: Arc<dyn Db>,
        fail_put: Option<Vec<u8>>,
        fail_delete: Option<Vec<u8>>,
    }

    impl Db for FailingDb {
        fn get(&self, key: &[u8]) -> Result<Vec<u8>, DbError> {
            self.inner.get(key)
        }
        fn has(&self, key: &[u8]) -> Result<bool, DbError> {
            self.inner.has(key)
        }
        fn put(&self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
            if self.fail_put.as_deref() == Some(key) {
                return Err(DbError::Other("injected storage write failure".to_owned()));
            }
            self.inner.put(key, value)
        }
        fn delete(&self, key: &[u8]) -> Result<(), DbError> {
            if self.fail_delete.as_deref() == Some(key) {
                return Err(DbError::Other("injected storage write failure".to_owned()));
            }
            self.inner.delete(key)
        }
        fn new_iterator(&self, prefix: &[u8]) -> Box<dyn StorageIterator> {
            self.inner.new_iterator(prefix)
        }
        fn subset(&self, prefix: &[u8]) -> Arc<dyn Db> {
            self.inner.subset(prefix)
        }
        fn snapshot(&self) -> Arc<dyn Db> {
            self.inner.snapshot()
        }
        fn changes(&self) -> Result<Patch, DbError> {
            self.inner.changes()
        }
        fn apply(&self, patch: &Patch) -> Result<(), DbError> {
            self.inner.apply(patch)
        }
    }

    impl Account for PillarTestContext {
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
            if self.fail_put.is_some() || self.fail_delete.is_some() {
                Arc::new(FailingDb {
                    inner: self.account.storage(),
                    fail_put: self.fail_put.clone(),
                    fail_delete: self.fail_delete.clone(),
                })
            } else {
                self.account.storage()
            }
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

    impl PillarReader for PillarTestContext {
        fn get_pillar_weights(&self) -> Result<HashMap<String, BigInt>, ConsensusError> {
            Ok(HashMap::new())
        }
        fn epoch_ticker(&self) -> Arc<dyn Ticker> {
            Arc::new(new_ticker(
                unix_secs_to_system_time(0),
                Duration::from_secs(1),
            ))
        }
        fn epoch_stats(&self, epoch: u64) -> Result<Option<EpochStats>, ConsensusError> {
            if let Some(stats) = self.epoch_stats_map.get(&epoch) {
                Ok(Some(stats.clone()))
            } else {
                Ok(Some(EpochStats {
                    epoch,
                    pillars: HashMap::new(),
                    total_weight: BigInt::ZERO,
                    total_blocks: 0,
                }))
            }
        }
        fn get_pillar_delegations_by_epoch(
            &self,
            epoch: u64,
        ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError> {
            Ok(self
                .pillar_delegations
                .get(&epoch)
                .cloned()
                .unwrap_or_default())
        }
    }

    impl AccountVmContext for PillarTestContext {
        fn params(&self) -> &Arc<ProtocolParams> {
            &self.params
        }
        fn cache_store(&self) -> Option<Arc<dyn Cache>> {
            Some(Arc::new(TestSporkCache {
                active: self.active_sporks.clone(),
            }))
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

    struct TermsHarness {
        ctx: PillarTestContext,
    }

    impl TermsHarness {
        fn new(terms_enforced: bool, give_block: u8, give_delegate: u8, last_epoch: u64) -> Self {
            let owner = terms_test_address(1);
            let reward_addr = terms_test_address(2);
            let backer = terms_test_address(3);

            let mut ctx = PillarTestContext::new(0, true);
            if terms_enforced {
                ctx.active_sporks.insert(EPOCH_REWARD_TERMS_SPORK.spork_id);
            }

            PillarInfo {
                name: GoString::from(TERMS_PILLAR_NAME),
                block_producing_address: owner,
                reward_withdraw_address: reward_addr,
                stake_address: owner,
                amount: PILLAR_STAKE_AMOUNT.clone(),
                registration_time: 0,
                revoke_time: 0,
                give_block_reward_percentage: give_block,
                give_delegate_reward_percentage: give_delegate,
                pillar_type: NORMAL_PILLAR_TYPE,
            }
            .save(&*ctx.storage())
            .unwrap();
            LastEpochUpdate { last_epoch: 0 }
                .save(&*ctx.storage())
                .unwrap();

            for e in 1..=last_epoch {
                let mut pillars = HashMap::new();
                pillars.insert(
                    TERMS_PILLAR_NAME.to_owned(),
                    EpochPillarStats {
                        epoch: e,
                        block_num: 10,
                        expected_block_num: 10,
                        weight: BigInt::from(1000),
                        name: TERMS_PILLAR_NAME.to_owned(),
                    },
                );
                ctx.epoch_stats_map.insert(
                    e,
                    EpochStats {
                        epoch: e,
                        pillars,
                        total_weight: BigInt::from(1000),
                        total_blocks: 10,
                    },
                );
                let mut backers = HashMap::new();
                backers.insert(backer, BigInt::from(1000));
                let mut del_map = HashMap::new();
                del_map.insert(
                    TERMS_PILLAR_NAME.to_owned(),
                    PillarDelegationDetail {
                        delegation: PillarDelegation {
                            name: TERMS_PILLAR_NAME.to_owned(),
                            producing: owner,
                            weight: BigInt::from(1000),
                        },
                        backers,
                    },
                );
                ctx.pillar_delegations.insert(e, del_map);
            }

            Self { ctx }
        }

        fn set_terms_enforced(&mut self, enforced: bool) {
            if enforced {
                self.ctx
                    .active_sporks
                    .insert(EPOCH_REWARD_TERMS_SPORK.spork_id);
            } else {
                self.ctx
                    .active_sporks
                    .remove(&EPOCH_REWARD_TERMS_SPORK.spork_id);
            }
        }

        fn update(
            &mut self,
            unix: i64,
            reward_addr: Address,
            give_block: u8,
            give_delegate: u8,
        ) -> VmResult<()> {
            let owner = terms_test_address(1);
            self.ctx.set_frontier(unix);
            let method = UpdatePillarMethod {
                method_name: UPDATE_PILLAR_METHOD_NAME,
            };
            let mut blk = AccountBlock {
                address: owner,
                to_address: PILLAR_CONTRACT,
                block_type: BLOCK_TYPE_USER_SEND,
                amount: BigInt::ZERO,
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
            method.receive_block(&mut self.ctx, &mut blk)?;
            Ok(())
        }

        fn must_update(&mut self, unix: i64, give_block: u8, give_delegate: u8) {
            self.update(unix, terms_test_address(2), give_block, give_delegate)
                .unwrap();
        }

        fn settle(&mut self, unix: i64, want_last: i64) {
            self.ctx.set_frontier(unix);
            update_pillar_rewards(&self.ctx).unwrap();
            let last = definition::get_last_epoch_update(&*self.ctx.storage()).unwrap();
            assert_eq!(last.last_epoch, want_last);
        }

        fn expect_epoch(&self, epoch: u64, give_block: u8, give_delegate: u8) {
            let reward_addr = terms_test_address(2);
            let backer = terms_test_address(3);
            let storage = self.ctx.storage();

            let history = definition::get_pillar_epoch_history_list(&*storage, epoch).unwrap();
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].name.as_bytes(), TERMS_PILLAR_NAME.as_bytes());
            assert_eq!(history[0].give_block_reward_percentage, give_block);
            assert_eq!(history[0].give_delegate_reward_percentage, give_delegate);

            let (want_del, want_pillar, total) = expected_split(epoch, give_block, give_delegate);
            let delegator =
                definition::get_reward_deposit_history(&*storage, epoch, &backer).unwrap();
            let pillar =
                definition::get_reward_deposit_history(&*storage, epoch, &reward_addr).unwrap();
            assert_eq!(delegator.znn, want_del);
            assert_eq!(pillar.znn, want_pillar);
            assert_eq!(&delegator.znn + &pillar.znn, total);
            assert!(delegator.qsr.is_zero() && pillar.qsr.is_zero());
        }

        fn expect_deposits(&self, splits: &HashMap<u64, (u8, u8)>) {
            let reward_addr = terms_test_address(2);
            let backer = terms_test_address(3);
            let mut want_del = BigInt::ZERO;
            let mut want_pillar = BigInt::ZERO;
            for (&epoch, &(gb, gd)) in splits {
                let (d, p, _) = expected_split(epoch, gb, gd);
                want_del += d;
                want_pillar += p;
            }
            let delegator = definition::get_reward_deposit(&*self.ctx.storage(), &backer).unwrap();
            let pillar =
                definition::get_reward_deposit(&*self.ctx.storage(), &reward_addr).unwrap();
            assert_eq!(delegator.znn, want_del);
            assert_eq!(pillar.znn, want_pillar);
        }

        fn expect_terms(&self, want: &[(u64, u8, u8)]) {
            let list =
                definition::get_pillar_epoch_terms_list(&*self.ctx.storage(), TERMS_PILLAR_NAME)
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

    fn epoch_rewards(epoch: u64) -> (BigInt, BigInt) {
        let (del_per_mom, block_per_mom) = pillar_reward_per_momentum(epoch);
        (block_per_mom * 10, del_per_mom * 10)
    }

    fn expected_split(epoch: u64, give_block: u8, give_delegate: u8) -> (BigInt, BigInt, BigInt) {
        let (block, delegation) = epoch_rewards(epoch);
        let total = &block + &delegation;
        let delegator = (&block * BigInt::from(give_block)
            + &delegation * BigInt::from(give_delegate))
            / BigInt::from(100);
        let pillar = &total - &delegator;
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

        let storage = h.ctx.storage();
        let backer = terms_test_address(3);
        let reward_addr = terms_test_address(2);
        assert_eq!(
            definition::get_reward_deposit_history(&*storage, 1, &backer)
                .unwrap()
                .znn
                .to_string(),
            "400000000"
        );
        assert_eq!(
            definition::get_reward_deposit_history(&*storage, 1, &reward_addr)
                .unwrap()
                .znn
                .to_string(),
            "833333330"
        );
        assert_eq!(
            definition::get_reward_deposit_history(&*storage, 2, &backer)
                .unwrap()
                .znn
                .to_string(),
            "433333332"
        );
        assert_eq!(
            definition::get_reward_deposit_history(&*storage, 2, &reward_addr)
                .unwrap()
                .znn
                .to_string(),
            "799999998"
        );
        assert_eq!(
            definition::get_reward_deposit(&*storage, &backer)
                .unwrap()
                .znn
                .to_string(),
            "833333332"
        );
        assert_eq!(
            definition::get_reward_deposit(&*storage, &reward_addr)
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

        let pillar = definition::get_pillar_info(&*h.ctx.storage(), TERMS_PILLAR_NAME).unwrap();
        assert_eq!(pillar.reward_withdraw_address, new_reward);
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_ChangeBetweenSettlementBatches`.
    #[test]
    fn epoch_reward_terms_change_between_settlement_batches() {
        let due = (MAX_REWARD_EPOCHS_PER_CALL + 5) as u64;
        for (terms_enforced, later_batch) in [(true, (0u8, 100u8)), (false, (0u8, 0u8))] {
            let mut h = TermsHarness::new(terms_enforced, 0, 100, due);
            assert!(h.ctx.dp_enforced);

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
        let base = new_mem_db();
        for (i, &e) in epochs[..4].iter().enumerate() {
            PillarEpochTerms {
                name: GoString::from(TERMS_PILLAR_NAME),
                effective_epoch: e,
                give_block_reward_percentage: i as u8,
                give_delegate_reward_percentage: (e % 101) as u8,
            }
            .save(&*base)
            .unwrap();
        }
        PillarEpochTerms {
            name: GoString::from("other"),
            effective_epoch: 300,
            give_block_reward_percentage: 99,
            give_delegate_reward_percentage: 0,
        }
        .save(&*base)
        .unwrap();
        let storage = base.snapshot();
        for (i, &e) in epochs[4..].iter().enumerate() {
            PillarEpochTerms {
                name: GoString::from(TERMS_PILLAR_NAME),
                effective_epoch: e,
                give_block_reward_percentage: (4 + i) as u8,
                give_delegate_reward_percentage: (e % 101) as u8,
            }
            .save(&*storage)
            .unwrap();
        }

        let list = definition::get_pillar_epoch_terms_list(&*storage, TERMS_PILLAR_NAME).unwrap();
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

        let missing = definition::get_pillar_epoch_terms_list(&*storage, "missing").unwrap();
        assert_eq!(governing_terms_index(&missing, 5), None);

        let late = new_mem_db();
        PillarEpochTerms {
            name: GoString::from(TERMS_PILLAR_NAME),
            effective_epoch: 10,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
        }
        .save(&*late)
        .unwrap();
        let late_list = definition::get_pillar_epoch_terms_list(&*late, TERMS_PILLAR_NAME).unwrap();
        assert_eq!(governing_terms_index(&late_list, 9), None);
    }

    /// 1:1 port of Go `pillar_epoch_terms_test.go::TestEpochRewardTerms_WriteFailuresAreReturned`.
    #[test]
    fn epoch_reward_terms_write_failures_are_returned() {
        // 1. baseline put failure
        {
            let mut h = TermsHarness::new(true, 0, 100, 1);
            h.ctx.fail_put = Some(definition::get_pillar_epoch_terms_key(TERMS_PILLAR_NAME, 0));
            let err = h.update(2, terms_test_address(2), 0, 0).unwrap_err();
            assert!(err.to_string().contains("injected storage write failure"));
        }
        // 2. new terms put failure
        {
            let mut h = TermsHarness::new(true, 0, 100, 1);
            h.ctx.fail_put = Some(definition::get_pillar_epoch_terms_key(TERMS_PILLAR_NAME, 3));
            let err = h.update(2, terms_test_address(2), 0, 0).unwrap_err();
            assert!(err.to_string().contains("injected storage write failure"));
        }
        // 3. update prune delete failure
        {
            let mut h = TermsHarness::new(true, 0, 100, 2);
            h.must_update(2, 10, 10);
            h.settle(settle_time(2), 2);
            h.expect_terms(&[(0, 0, 100), (3, 10, 10)]);
            h.ctx.fail_delete = Some(definition::get_pillar_epoch_terms_key(TERMS_PILLAR_NAME, 0));
            let err = h
                .update(settle_time(2), terms_test_address(2), 20, 20)
                .unwrap_err();
            assert!(err.to_string().contains("injected storage write failure"));
        }
        // 4. settlement prune delete failure
        {
            let mut h = TermsHarness::new(true, 0, 100, 3);
            h.must_update(2, 10, 10);
            h.ctx.fail_delete = Some(definition::get_pillar_epoch_terms_key(TERMS_PILLAR_NAME, 0));
            h.ctx.set_frontier(settle_time(3));
            let err = update_pillar_rewards(&h.ctx).unwrap_err();
            assert!(err.to_string().contains("injected storage write failure"));
        }
        // 5. epoch history put failure
        {
            let mut h = TermsHarness::new(true, 0, 100, 1);
            h.must_update(1, 10, 10);
            h.ctx.fail_put = Some(definition::get_pillar_epoch_history_entry_key(
                1,
                TERMS_PILLAR_NAME,
            ));
            h.ctx.set_frontier(settle_time(1));
            let err = update_pillar_rewards(&h.ctx).unwrap_err();
            assert!(err.to_string().contains("injected storage write failure"));
        }
    }

    fn seed_bound_pillar(ctx: &mut PillarTestContext, epochs_to_make_due: usize) {
        let addr = Address::parse("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz").unwrap();
        PillarInfo {
            name: GoString::from("testpillar"),
            block_producing_address: addr,
            reward_withdraw_address: addr,
            stake_address: addr,
            amount: BigInt::from(100),
            registration_time: 0,
            revoke_time: 0,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
            pillar_type: ANY_PILLAR_TYPE,
        }
        .save(&*ctx.storage())
        .unwrap();

        for e in 1..=epochs_to_make_due as u64 {
            let mut pillars = HashMap::new();
            pillars.insert(
                "testpillar".to_owned(),
                EpochPillarStats {
                    epoch: 0,
                    block_num: 1,
                    expected_block_num: 1,
                    weight: BigInt::from(100),
                    name: "testpillar".to_owned(),
                },
            );
            ctx.epoch_stats_map.insert(
                e,
                EpochStats {
                    epoch: e,
                    pillars,
                    total_weight: BigInt::from(100),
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
                        weight: BigInt::from(100),
                    },
                    backers: HashMap::new(),
                },
            );
            ctx.pillar_delegations.insert(e, del_map);
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdatePillarRewardsCappedAtMaxRewardEpochsPerCall`.
    #[test]
    fn update_pillar_rewards_capped_at_max_reward_epochs_per_call() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 5;
        let mut ctx = PillarTestContext::new(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_bound_pillar(&mut ctx, epochs_to_make_due);

        update_pillar_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
                .unwrap()
                .last_epoch,
            MAX_REWARD_EPOCHS_PER_CALL as i64
        );

        update_pillar_rewards(&ctx).unwrap();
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
            assert!(h.qsr.is_zero());
            history_before.insert(epoch, h);
        }

        update_pillar_rewards(&ctx).unwrap();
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

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdatePillarRewardsCapDoesNotSkipEpoch`.
    #[test]
    fn update_pillar_rewards_cap_does_not_skip_epoch() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL;
        let mut ctx = PillarTestContext::new(epochs_to_make_due as i64 + 1 + 3600, true);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_bound_pillar(&mut ctx, epochs_to_make_due);

        update_pillar_rewards(&ctx).unwrap();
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
            assert!(h.qsr.is_zero());
        }
    }

    /// 1:1 port of Go `epoch_reward_bound_test.go::TestUpdatePillarRewardsUncappedBeforeSpork`.
    #[test]
    fn update_pillar_rewards_uncapped_before_spork() {
        let epochs_to_make_due = MAX_REWARD_EPOCHS_PER_CALL + 20;
        let mut ctx = PillarTestContext::new(epochs_to_make_due as i64 + 1 + 3600, false);
        LastEpochUpdate { last_epoch: 0 }
            .save(&*ctx.storage())
            .unwrap();
        seed_bound_pillar(&mut ctx, epochs_to_make_due);

        update_pillar_rewards(&ctx).unwrap();
        assert_eq!(
            definition::get_last_epoch_update(&*ctx.storage())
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

        let mut ctx = PillarTestContext::new(1_000, true);
        let lock = ctx.params.pillar_epoch_lock_time;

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
            qsr: PILLAR_QSR_STAKE_BASE_AMOUNT.clone(),
        }
        .save(&*ctx.storage())
        .unwrap();
        let mut reg_blk = AccountBlock {
            address: owner,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: PILLAR_STAKE_AMOUNT.clone(),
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
        let burns = reg.receive_block(&mut ctx, &mut reg_blk).unwrap();
        assert_eq!(burns.len(), 1);
        assert_eq!(burns[0].to_address, TOKEN_CONTRACT);
        assert_eq!(burns[0].token_standard, QSR_TOKEN_STANDARD);
        assert_eq!(burns[0].amount, *PILLAR_QSR_STAKE_BASE_AMOUNT);

        // Next normal pillar QSR cost increased by 10,000 QSR.
        assert_eq!(
            get_qsr_cost_for_next_pillar(&ctx).unwrap(),
            &*PILLAR_QSR_STAKE_BASE_AMOUNT + &*PILLAR_QSR_STAKE_INCREASE_AMOUNT
        );

        // Delegate & undelegate.
        let mut del_blk = AccountBlock {
            address: backer,
            amount: BigInt::ZERO,
            data: ABI_PILLARS.pack_method_panic(
                DELEGATE_METHOD_NAME,
                &[AbiValue::from(&GoString::from("Pillar-1"))],
            ),
            ..Default::default()
        };
        del.receive_block(&mut ctx, &mut del_blk).unwrap();
        assert_eq!(
            definition::get_delegation_info(&*ctx.storage(), backer)
                .unwrap()
                .name
                .as_bytes(),
            b"Pillar-1"
        );

        let mut undel_blk = AccountBlock {
            address: backer,
            amount: BigInt::ZERO,
            data: ABI_PILLARS.pack_method_panic(UNDELEGATE_METHOD_NAME, &[]),
            ..Default::default()
        };
        undel.receive_block(&mut ctx, &mut undel_blk).unwrap();
        assert!(undel
            .receive_block(&mut ctx, &mut undel_blk)
            .unwrap_err()
            .is_vm_error(VmError::DataNonExistent));

        // Legacy pillar registration with real secp256k1 signature + slot decrement.
        let mut secret = [0u8; 32];
        secret[31] = 42;
        let sk = SecpSigningKey::from_bytes((&secret).into()).unwrap();
        let uncompressed = sk.verifying_key().to_encoded_point(false);
        let pub_bytes = uncompressed.as_bytes();
        let pub_b64 = encode_base64_std(pub_bytes);
        let digest = get_legacy_pillar_swap_message(&pub_b64, backer);
        let (sig, recid) = sk.sign_prehash_recoverable(&digest).unwrap();
        let mut old_sig = [0u8; 65];
        old_sig[0] = recid.to_byte().wrapping_add(31);
        old_sig[1..65].copy_from_slice(&sig.to_bytes());
        let sig_b64 = encode_base64_std(&old_sig);

        let key_id_hash = pub_key_to_key_id_hash(pub_bytes);
        LegacyPillarEntry {
            pillar_count: 1,
            key_id_hash,
        }
        .save(&*ctx.storage())
        .unwrap();
        QsrDeposit {
            address: backer,
            qsr: PILLAR_QSR_STAKE_BASE_AMOUNT.clone(),
        }
        .save(&*ctx.storage())
        .unwrap();

        let mut legacy_blk = AccountBlock {
            address: backer,
            token_standard: ZNN_TOKEN_STANDARD,
            amount: PILLAR_STAKE_AMOUNT.clone(),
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
        let legacy_burns = legacy_reg.receive_block(&mut ctx, &mut legacy_blk).unwrap();
        assert_eq!(legacy_burns.len(), 1);
        assert_eq!(legacy_burns[0].amount, *PILLAR_QSR_STAKE_BASE_AMOUNT);
        assert!(matches!(
            definition::get_legacy_pillar_entry(&*ctx.storage(), key_id_hash),
            Err(DefinitionError::Vm(VmError::DataNonExistent))
        ));

        // Revoke Pillar-1 inside revoke window.
        let mut rev_blk = AccountBlock {
            address: owner,
            amount: BigInt::ZERO,
            data: ABI_PILLARS.pack_method_panic(
                REVOKE_METHOD_NAME,
                &[AbiValue::from(&GoString::from("Pillar-1"))],
            ),
            ..Default::default()
        };
        assert!(rev
            .receive_block(&mut ctx, &mut rev_blk)
            .unwrap_err()
            .is_vm_error(VmError::RevokeNotDue));

        ctx.set_frontier(1_000 + lock);
        let refunds = rev.receive_block(&mut ctx, &mut rev_blk).unwrap();
        assert_eq!(refunds.len(), 1);
        assert_eq!(refunds[0].to_address, owner);
        assert_eq!(refunds[0].amount, *PILLAR_STAKE_AMOUNT);

        // Delegating to revoked pillar fails with NotActive.
        assert!(del
            .receive_block(&mut ctx, &mut del_blk)
            .unwrap_err()
            .is_vm_error(VmError::NotActive));
    }
}
