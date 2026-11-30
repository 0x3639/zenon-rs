//! Accelerator-Z embedded contract (`vm/embedded/implementation/accelerator.go`).
//!
//! 1:1 port of Go `IsAcceleratorRunning`, `CreateProjectMethod`, `AddPhaseMethod`,
//! `UpdateEmbeddedAcceleratorMethod`, and `UpdatePhaseMethod`, plus all unit tests from
//! `accelerator_electorate_test.go` and `accelerator_final_tally_test.go`.

use std::collections::HashSet;
use std::sync::LazyLock;

use num_bigint::{BigInt, Sign};
use regex::Regex;
use zenon_abi::abi::AbiValue;
use zenon_abi::constants::{
    PlasmaTable, VmError, PROJECT_CREATION_AMOUNT, PROJECT_DESCRIPTION_LENGTH_MAX,
    PROJECT_NAME_LENGTH_MAX, PROJECT_QSR_MAXIMUM_FUNDS, PROJECT_ZNN_MAXIMUM_FUNDS,
    VOTE_ACCEPTANCE_THRESHOLD,
};
use zenon_abi::definition::{
    self, AcceleratorParam, Phase, PillarInfo, Project, VotableHash, ABI_ACCELERATOR,
    ACTIVE_STATUS, CLOSED_STATUS, COMPLETED_STATUS, PAID_STATUS, VOTING_STATUS,
};
use zenon_abi::GoString;
use zenon_common::errors::deal_with_err;
use zenon_common::logs::targets;
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Hash, ACCELERATOR_CONTRACT, QSR_TOKEN_STANDARD, ZNN_TOKEN_STANDARD};
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::implementation::common::check_and_perform_update;
use crate::embedded::EmbeddedMethod;
use crate::error::{VmExecError, VmResult};
use crate::vm_context::AccountVmContext;

static RE_ACCELERATOR_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([Hh][Tt][Tt][Pp][Ss]?://)?[a-zA-Z0-9]{2,60}\.[a-zA-Z]{1,6}([-a-zA-Z0-9()@:%_+.~#?&/=]{0,100})$",
    )
    .expect("valid regex")
});

/// Fails with [`VmError::AcceleratorEnded`] once more than `params.accelerator_duration` seconds
/// have elapsed since the genesis momentum (`implementation.IsAcceleratorRunning`).
pub fn is_accelerator_running(context: &dyn AccountVmContext) -> VmResult<()> {
    let frontier_momentum = context
        .get_frontier_momentum()?
        .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
    let genesis_momentum = context.get_genesis_momentum();

    let genesis_unix = system_time_to_unix_secs(genesis_momentum.timestamp_time());
    let frontier_unix = system_time_to_unix_secs(frontier_momentum.timestamp_time());

    if genesis_unix.saturating_add(context.params().accelerator_duration) < frontier_unix {
        return Err(VmError::AcceleratorEnded.into());
    }
    Ok(())
}

fn check_meta_data_static(param: &AcceleratorParam) -> VmResult<()> {
    if param.name.is_empty() || param.name.len() > PROJECT_NAME_LENGTH_MAX {
        return Err(VmError::InvalidName.into());
    }
    if param.description.is_empty() || param.description.len() > PROJECT_DESCRIPTION_LENGTH_MAX {
        return Err(VmError::InvalidDescription.into());
    }
    if param.url.is_empty() {
        return Err(VmError::ForbiddenParam.into());
    }
    let url_str = param.url.as_str().map_err(|_| VmError::ForbiddenParam)?;
    if !RE_ACCELERATOR_URL.is_match(url_str) {
        return Err(VmError::ForbiddenParam.into());
    }
    if param.znn_funds_needed > *PROJECT_ZNN_MAXIMUM_FUNDS
        || param.qsr_funds_needed > *PROJECT_QSR_MAXIMUM_FUNDS
    {
        return Err(VmError::AcceleratorInvalidFunds.into());
    }
    Ok(())
}

fn check_received_funds(context: &dyn AccountVmContext, project: &Project) -> bool {
    let storage = context.storage();
    let mut znn_funds = project.znn_funds_needed.clone();
    let mut qsr_funds = project.qsr_funds_needed.clone();
    for &phase_id in &project.phase_ids {
        let Ok(phase) = definition::get_phase_entry(&*storage, phase_id) else {
            continue;
        };
        znn_funds -= &phase.znn_funds_needed;
        qsr_funds -= &phase.qsr_funds_needed;
    }
    znn_funds.sign() == Sign::NoSign && qsr_funds.sign() == Sign::NoSign
}

fn check_phase_funds(context: &dyn AccountVmContext, project: &Project) -> VmResult<()> {
    let storage = context.storage();

    let mut znn_phase_funds = BigInt::ZERO;
    for &phase_id in &project.phase_ids {
        let Ok(phase) = definition::get_phase_entry(&*storage, phase_id) else {
            continue;
        };
        if phase.znn_funds_needed > project.znn_funds_needed {
            return Err(VmError::AcceleratorInvalidFunds.into());
        }
        znn_phase_funds += &phase.znn_funds_needed;
    }
    if znn_phase_funds > project.znn_funds_needed
        || project.znn_funds_needed > *PROJECT_ZNN_MAXIMUM_FUNDS
    {
        return Err(VmError::AcceleratorInvalidFunds.into());
    }

    let mut qsr_phase_funds = BigInt::ZERO;
    for &phase_id in &project.phase_ids {
        let Ok(phase) = definition::get_phase_entry(&*storage, phase_id) else {
            continue;
        };
        if phase.qsr_funds_needed > project.qsr_funds_needed {
            return Err(VmError::AcceleratorInvalidFunds.into());
        }
        qsr_phase_funds += &phase.qsr_funds_needed;
    }
    if qsr_phase_funds > project.qsr_funds_needed
        || project.qsr_funds_needed > *PROJECT_QSR_MAXIMUM_FUNDS
    {
        return Err(VmError::AcceleratorInvalidFunds.into());
    }

    Ok(())
}

/// `CreateProject` embedded method (`implementation.CreateProjectMethod`).
#[derive(Debug, Clone, Copy)]
pub struct CreateProjectMethod {
    pub method_name: &'static str,
}

impl CreateProjectMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<AcceleratorParam> {
        let mut vals = ABI_ACCELERATOR
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(AcceleratorParam {
            id: Hash::ZERO,
            name: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            description: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            url: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            znn_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
            qsr_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for CreateProjectMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        check_meta_data_static(&param)?;

        if block.token_standard != ZNN_TOKEN_STANDARD || block.amount != *PROJECT_CREATION_AMOUNT {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        block.data = ABI_ACCELERATOR.pack_method(
            self.method_name,
            &[
                AbiValue::from(&param.name),
                AbiValue::from(&param.description),
                AbiValue::from(&param.url),
                AbiValue::from(&param.znn_funds_needed),
                AbiValue::from(&param.qsr_funds_needed),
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
        is_accelerator_running(context)?;

        let param = deal_with_err(self.unpack(&send_block.data));
        let frontier_momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let frontier_unix = system_time_to_unix_secs(frontier_momentum.timestamp_time());

        let project = Project {
            id: send_block.hash,
            owner: send_block.address,
            name: param.name,
            description: param.description,
            url: param.url,
            znn_funds_needed: param.znn_funds_needed,
            qsr_funds_needed: param.qsr_funds_needed,
            creation_timestamp: frontier_unix,
            last_update_timestamp: frontier_unix,
            status: VOTING_STATUS,
            phase_ids: Vec::new(),
        };

        let storage = context.storage();
        project.save(&*storage);

        VotableHash {
            id: send_block.hash,
            exists: true,
        }
        .save(&*storage);

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "accelerator",
            project = ?project,
            "successfully create project"
        );
        Ok(Vec::new())
    }
}

/// `AddPhase` embedded method (`implementation.AddPhaseMethod`).
#[derive(Debug, Clone, Copy)]
pub struct AddPhaseMethod {
    pub method_name: &'static str,
}

impl AddPhaseMethod {
    /// Returns a zero fee (kept for Go API parity).
    pub fn fee(&self) -> VmResult<BigInt> {
        Ok(BigInt::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> VmResult<AcceleratorParam> {
        let mut vals = ABI_ACCELERATOR
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(AcceleratorParam {
            id: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_hash()
                .map_err(|_| VmError::UnpackError)?,
            name: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            description: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            url: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            znn_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
            qsr_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for AddPhaseMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        check_meta_data_static(&param)?;

        block.data = ABI_ACCELERATOR.pack_method(
            self.method_name,
            &[
                param.id.into(),
                AbiValue::from(&param.name),
                AbiValue::from(&param.description),
                AbiValue::from(&param.url),
                AbiValue::from(&param.znn_funds_needed),
                AbiValue::from(&param.qsr_funds_needed),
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
        is_accelerator_running(context)?;

        let param = deal_with_err(self.unpack(&send_block.data));
        let storage = context.storage();

        let Ok(mut project) = definition::get_project_entry(&*storage, param.id) else {
            return Err(VmError::DataNonExistent.into());
        };
        if project.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }
        if project.status != ACTIVE_STATUS {
            return Err(VmError::PermissionDenied.into());
        }

        if let Ok(current_phase) = project.get_current_phase(&*storage) {
            if current_phase.status != PAID_STATUS {
                return Err(VmError::PermissionDenied.into());
            }
        }

        let frontier_momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let frontier_unix = system_time_to_unix_secs(frontier_momentum.timestamp_time());

        let phase = Phase {
            id: send_block.hash,
            project_id: project.id,
            name: param.name,
            description: param.description,
            url: param.url,
            znn_funds_needed: param.znn_funds_needed,
            qsr_funds_needed: param.qsr_funds_needed,
            creation_timestamp: frontier_unix,
            accepted_timestamp: 0,
            status: VOTING_STATUS,
        };
        phase.save(&*storage);

        project.phase_ids.push(phase.id);
        project.last_update_timestamp = frontier_unix;
        project.save(&*storage);

        VotableHash {
            id: send_block.hash,
            exists: true,
        }
        .save(&*storage);

        check_phase_funds(context, &project)?;

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "accelerator",
            phase = ?phase,
            "successfully created phase"
        );
        Ok(Vec::new())
    }
}

struct AcceleratorElectorate {
    names: HashSet<GoString>,
    num_pillars: u32,
}

impl AcceleratorElectorate {
    fn from_pillars(pillar_list: &[PillarInfo]) -> Self {
        let mut names = HashSet::with_capacity(pillar_list.len());
        for pillar in pillar_list {
            names.insert(pillar.name.clone());
        }
        Self {
            names,
            num_pillars: pillar_list.len() as u32,
        }
    }
}

fn check_accelerator_votes(
    context: &dyn AccountVmContext,
    id: Hash,
    electorate: &AcceleratorElectorate,
) -> bool {
    let storage = context.storage();
    let breakdown = if context.is_dynamic_plasma_spork_enforced() {
        definition::get_vote_breakdown_for_pillars(&*storage, id, Some(&electorate.names))
    } else {
        definition::get_vote_breakdown(&*storage, id)
    };

    let mut ok = true;
    if breakdown.yes <= breakdown.no {
        ok = false;
    }
    if (breakdown.total as u64) * 100
        <= (electorate.num_pillars as u64) * (VOTE_ACCEPTANCE_THRESHOLD as u64)
    {
        ok = false;
    }

    tracing::debug!(
        target: targets::EMBEDDED,
        contract = "accelerator",
        votes = ?breakdown,
        status = ok,
        "check accelerator votes"
    );
    ok
}

/// `Update` embedded method for the Accelerator contract
/// (`implementation.UpdateEmbeddedAcceleratorMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdateEmbeddedAcceleratorMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdateEmbeddedAcceleratorMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        if ABI_ACCELERATOR
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if block.amount.sign() != Sign::NoSign {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        block.data = ABI_ACCELERATOR.pack_method(self.method_name, &[])?;
        Ok(())
    }

    fn receive_block(
        &self,
        context: &mut dyn AccountVmContext,
        send_block: &mut AccountBlock,
    ) -> VmResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, context.params())?;
        is_accelerator_running(context)?;
        check_and_perform_update(context)?;

        let storage = context.storage();
        let mut project_list = definition::get_project_list(&*storage)?;

        let pillar_list = context
            .momentum_store()
            .ok_or_else(|| VmExecError::Other("momentum store missing".into()))?
            .get_active_pillars()?;
        let electorate = AcceleratorElectorate::from_pillars(&pillar_list);

        let frontier_momentum = context
            .get_frontier_momentum()?
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let frontier_unix = system_time_to_unix_secs(frontier_momentum.timestamp_time());

        let mut blocks = Vec::new();
        let mut znn_balance = context.get_balance(ZNN_TOKEN_STANDARD)?;
        let mut qsr_balance = context.get_balance(QSR_TOKEN_STANDARD)?;

        // Stable sort oldest current phase first (projects without phases sort at frontier_unix).
        project_list.sort_by_key(|project| match project.get_current_phase(&*storage) {
            Ok(phase) => phase.creation_timestamp,
            Err(_) => frontier_unix,
        });

        let voting_period = context.params().accelerator_project_voting_period;
        let max_blocks = context.params().max_blocks_per_update;
        let dp_enforced = context.is_dynamic_plasma_spork_enforced();

        for mut project in project_list {
            if project.status == VOTING_STATUS {
                if project.creation_timestamp.saturating_add(voting_period) >= frontier_unix {
                    let ok = check_accelerator_votes(context, project.id, &electorate);
                    tracing::debug!(
                        target: targets::EMBEDDED,
                        contract = "accelerator",
                        project_id = %project.id,
                        passed_votes = ok,
                        "project in voting period"
                    );
                    if ok {
                        project.status = ACTIVE_STATUS;
                        project.last_update_timestamp = frontier_unix;
                        project.save(&*storage);
                    }
                } else if dp_enforced {
                    let ok = check_accelerator_votes(context, project.id, &electorate);
                    tracing::debug!(
                        target: targets::EMBEDDED,
                        contract = "accelerator",
                        project_id = %project.id,
                        passed_votes = ok,
                        "project voting period expired, final tally"
                    );
                    if ok {
                        project.status = ACTIVE_STATUS;
                        project.last_update_timestamp = frontier_unix;
                    } else {
                        project.status = CLOSED_STATUS;
                    }
                    project.save(&*storage);
                } else {
                    project.status = CLOSED_STATUS;
                    project.save(&*storage);
                }
            } else if project.status == ACTIVE_STATUS {
                let Ok(mut phase) = project.get_current_phase(&*storage) else {
                    continue;
                };
                if phase.status == VOTING_STATUS {
                    if check_accelerator_votes(context, phase.id, &electorate)
                        && blocks.len() < max_blocks
                    {
                        if check_phase_funds(context, &project).is_err() {
                            continue;
                        }
                        if znn_balance < phase.znn_funds_needed {
                            continue;
                        }
                        if qsr_balance < phase.qsr_funds_needed {
                            continue;
                        }

                        let znn_block = AccountBlock {
                            address: ACCELERATOR_CONTRACT,
                            to_address: project.owner,
                            block_type: BLOCK_TYPE_CONTRACT_SEND,
                            amount: phase.znn_funds_needed.clone(),
                            token_standard: ZNN_TOKEN_STANDARD,
                            data: phase.id.bytes().to_vec(),
                            ..Default::default()
                        };
                        let qsr_block = AccountBlock {
                            address: ACCELERATOR_CONTRACT,
                            to_address: project.owner,
                            block_type: BLOCK_TYPE_CONTRACT_SEND,
                            amount: phase.qsr_funds_needed.clone(),
                            token_standard: QSR_TOKEN_STANDARD,
                            data: phase.id.bytes().to_vec(),
                            ..Default::default()
                        };

                        znn_balance -= &phase.znn_funds_needed;
                        blocks.push(znn_block);

                        qsr_balance -= &phase.qsr_funds_needed;
                        blocks.push(qsr_block);

                        phase.status = PAID_STATUS;
                        phase.accepted_timestamp = frontier_unix;
                        phase.save(&*storage);

                        project.last_update_timestamp = frontier_unix;
                        if check_received_funds(context, &project) {
                            project.status = COMPLETED_STATUS;
                        }
                        project.save(&*storage);

                        tracing::debug!(
                            target: targets::EMBEDDED,
                            contract = "accelerator",
                            project_id = %project.id,
                            phase_id = %phase.id,
                            znn_amount = %phase.znn_funds_needed,
                            qsr_amount = %phase.qsr_funds_needed,
                            "finishing and paying phase"
                        );
                    } else {
                        tracing::debug!(
                            target: targets::EMBEDDED,
                            contract = "accelerator",
                            project_id = %project.id,
                            phase_id = %phase.id,
                            "not enough votes to finish phase"
                        );
                    }
                }
            }
        }

        Ok(blocks)
    }
}

/// `UpdatePhase` embedded method (`implementation.UpdatePhaseMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdatePhaseMethod {
    pub method_name: &'static str,
}

impl UpdatePhaseMethod {
    fn unpack(&self, data: &[u8]) -> VmResult<AcceleratorParam> {
        let mut vals = ABI_ACCELERATOR
            .unpack_method(self.method_name, data)
            .map_err(|_| VmError::UnpackError)?
            .into_iter();
        Ok(AcceleratorParam {
            id: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_hash()
                .map_err(|_| VmError::UnpackError)?,
            name: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            description: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            url: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_go_string()
                .map_err(|_| VmError::UnpackError)?,
            znn_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
            qsr_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_big_int()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for UpdatePhaseMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> VmResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &mut AccountBlock,
        _params: &ProtocolParams,
    ) -> VmResult<()> {
        let param = self.unpack(&block.data)?;
        check_meta_data_static(&param)?;

        block.data = ABI_ACCELERATOR.pack_method(
            self.method_name,
            &[
                param.id.into(),
                AbiValue::from(&param.name),
                AbiValue::from(&param.description),
                AbiValue::from(&param.url),
                AbiValue::from(&param.znn_funds_needed),
                AbiValue::from(&param.qsr_funds_needed),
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
        is_accelerator_running(context)?;

        let param = deal_with_err(self.unpack(&send_block.data));
        let storage = context.storage();

        let Ok(mut project) = definition::get_project_entry(&*storage, param.id) else {
            return Err(VmError::DataNonExistent.into());
        };
        if project.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        let Ok(phase) = project.get_current_phase(&*storage) else {
            return Err(VmError::DataNonExistent.into());
        };
        if phase.status != VOTING_STATUS {
            return Err(VmError::PermissionDenied.into());
        }

        let frontier_momentum = deal_with_err(context.get_frontier_momentum())
            .ok_or_else(|| VmExecError::Other("frontier momentum missing".into()))?;
        let frontier_unix = system_time_to_unix_secs(frontier_momentum.timestamp_time());

        let new_phase = Phase {
            id: send_block.hash,
            project_id: project.id,
            name: param.name,
            description: param.description,
            url: param.url,
            znn_funds_needed: param.znn_funds_needed,
            qsr_funds_needed: param.qsr_funds_needed,
            creation_timestamp: frontier_unix,
            accepted_timestamp: 0,
            status: VOTING_STATUS,
        };
        new_phase.save(&*storage);

        if let Some(last) = project.phase_ids.last_mut() {
            *last = new_phase.id;
        }
        project.save(&*storage);

        check_phase_funds(context, &project)?;

        // Reset votes on the replaced phase.
        let votes = definition::get_all_pillar_votes(&*storage, phase.id);
        for vote in votes {
            tracing::debug!(
                target: targets::EMBEDDED,
                contract = "accelerator",
                old_pillar_vote = ?vote,
                "delete pillar vote due to phase update"
            );
            vote.delete(&*storage);
        }

        // Remove previous hash from votable hashes and register the new one.
        VotableHash {
            id: phase.id,
            exists: true,
        }
        .delete(&*storage);
        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "accelerator",
            old_phase_hash = %phase.id,
            "delete phase hash due to phase update"
        );

        VotableHash {
            id: send_block.hash,
            exists: true,
        }
        .save(&*storage);

        phase.delete(&*storage);

        tracing::debug!(
            target: targets::EMBEDDED,
            contract = "accelerator",
            old_phase = ?phase,
            new_phase = ?new_phase,
            "successfully updated phase"
        );
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use zenon_abi::constants::ACCELERATOR_PROJECT_VOTING_PERIOD;
    use zenon_abi::definition::{
        PillarVote, ABI_COMMON, ANY_PILLAR_TYPE, UPDATE_METHOD_NAME, VOTE_BY_NAME_METHOD_NAME,
        VOTE_BY_PROD_ADDRESS_METHOD_NAME, VOTE_NO, VOTE_YES,
    };
    use zenon_chain::store::Account;
    use zenon_common::types::{Address, HASH_SIZE};

    use super::*;
    use crate::embedded::implementation::common::{VoteByNameMethod, VoteByProdAddressMethod};
    use crate::embedded::implementation::group_a::test_support::{
        make_test_env, TestMomentumStore,
    };
    use crate::vm_context::AccountVmContextImpl;

    fn stake_addr() -> Address {
        Address::parse_panic("z1qzal6c5s9rjnnxd2z7dvdhjxpmmj4fmw56a0mz")
    }

    fn make_project_hash(n: u8) -> Hash {
        let mut raw = [0u8; HASH_SIZE];
        raw[HASH_SIZE - 1] = n;
        Hash(raw)
    }

    fn make_test_pillar(name: &str, stake: Address, prod: Address) -> PillarInfo {
        PillarInfo {
            name: GoString::from(name),
            block_producing_address: prod,
            reward_withdraw_address: stake,
            stake_address: stake,
            amount: BigInt::from(100),
            registration_time: 0,
            revoke_time: 0,
            give_block_reward_percentage: 0,
            give_delegate_reward_percentage: 0,
            pillar_type: ANY_PILLAR_TYPE,
        }
    }

    fn make_active_pillars(n: usize) -> Vec<PillarInfo> {
        let addr = stake_addr();
        (1..=n)
            .map(|i| make_test_pillar(&format!("p{i}"), addr, addr))
            .collect()
    }

    fn new_final_tally_env(
        frontier_unix: i64,
        dyn_plasma: bool,
    ) -> (AccountVmContextImpl, Arc<TestMomentumStore>) {
        let params = Arc::new(ProtocolParams::alphanet());
        let (ctx, m_store, _cache) = make_test_env(
            ACCELERATOR_CONTRACT,
            1000,
            frontier_unix,
            frontier_unix - 3600,
            dyn_plasma,
            params,
        );
        (ctx, m_store)
    }

    fn seed_project(ctx: &AccountVmContextImpl, id: Hash, creation_ts: i64, status: u8) {
        Project {
            id,
            owner: stake_addr(),
            name: GoString::from("test-project"),
            description: GoString::from("test"),
            url: GoString::from("https://example.com"),
            znn_funds_needed: BigInt::from(100),
            qsr_funds_needed: BigInt::from(100),
            creation_timestamp: creation_ts,
            last_update_timestamp: 0,
            status,
            phase_ids: Vec::new(),
        }
        .save(&*ctx.storage());

        VotableHash { id, exists: true }.save(&*ctx.storage());
    }

    fn seed_phase(
        ctx: &AccountVmContextImpl,
        id: Hash,
        project_id: Hash,
        creation_ts: i64,
        status: u8,
    ) {
        Phase {
            id,
            project_id,
            name: GoString::from("test-phase"),
            description: GoString::from("test"),
            url: GoString::from("https://example.com"),
            znn_funds_needed: BigInt::from(50),
            qsr_funds_needed: BigInt::from(50),
            creation_timestamp: creation_ts,
            accepted_timestamp: 0,
            status,
        }
        .save(&*ctx.storage());

        VotableHash { id, exists: true }.save(&*ctx.storage());
    }

    fn seed_vote(ctx: &AccountVmContextImpl, id: Hash, pillar_name: &str, vote: u8) {
        PillarVote {
            id,
            name: GoString::from(pillar_name),
            vote,
        }
        .save(&*ctx.storage());
    }

    fn run_accelerator_update(ctx: &mut AccountVmContextImpl) -> VmResult<Vec<AccountBlock>> {
        let method = UpdateEmbeddedAcceleratorMethod {
            method_name: UPDATE_METHOD_NAME,
        };
        let mut send_block = AccountBlock {
            address: stake_addr(),
            to_address: ACCELERATOR_CONTRACT,
            data: ABI_ACCELERATOR.pack_method_panic(UPDATE_METHOD_NAME, &[]),
            amount: BigInt::ZERO,
            ..Default::default()
        };
        method.receive_block(ctx, &mut send_block)
    }

    fn seed_turnout_from_revoked(
        ctx: &AccountVmContextImpl,
        m_store: &TestMomentumStore,
        project_id: Hash,
        creation_ts: i64,
    ) {
        seed_project(ctx, project_id, creation_ts, VOTING_STATUS);
        m_store.set_pillars(make_active_pillars(8));
        seed_vote(ctx, project_id, "p1", VOTE_YES);
        seed_vote(ctx, project_id, "p2", VOTE_YES);
        seed_vote(ctx, project_id, "revoked-a", VOTE_YES);
    }

    fn seed_majority_from_revoked(
        ctx: &AccountVmContextImpl,
        m_store: &TestMomentumStore,
        project_id: Hash,
        creation_ts: i64,
    ) {
        seed_project(ctx, project_id, creation_ts, VOTING_STATUS);
        m_store.set_pillars(make_active_pillars(3));
        seed_vote(ctx, project_id, "p1", VOTE_YES);
        seed_vote(ctx, project_id, "p2", VOTE_YES);
        seed_vote(ctx, project_id, "p3", VOTE_NO);
        seed_vote(ctx, project_id, "revoked-a", VOTE_NO);
        seed_vote(ctx, project_id, "revoked-b", VOTE_NO);
    }

    fn project_status(ctx: &AccountVmContextImpl, project_id: Hash) -> u8 {
        definition::get_project_entry(&*ctx.storage(), project_id)
            .unwrap()
            .status
    }

    // === accelerator_electorate_test.go ===

    #[test]
    fn test_accelerator_electorate_post_spork_revoked_vote_does_not_count_toward_turnout() {
        let frontier_unix = 2_000_000;

        // InWindow
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(21);
            seed_turnout_from_revoked(&ctx, &m_store, project_id, frontier_unix - 100);
            run_accelerator_update(&mut ctx).unwrap();
            assert_eq!(project_status(&ctx, project_id), VOTING_STATUS);
        }

        // ExpiredWindowFinalTally
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(22);
            seed_turnout_from_revoked(
                &ctx,
                &m_store,
                project_id,
                frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1,
            );
            run_accelerator_update(&mut ctx).unwrap();
            assert_eq!(project_status(&ctx, project_id), CLOSED_STATUS);
        }
    }

    #[test]
    fn test_accelerator_electorate_pre_spork_revoked_vote_still_counts() {
        let frontier_unix = 2_000_000;
        let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
        let project_id = make_project_hash(23);
        seed_turnout_from_revoked(&ctx, &m_store, project_id, frontier_unix - 100);
        run_accelerator_update(&mut ctx).unwrap();
        assert_eq!(project_status(&ctx, project_id), ACTIVE_STATUS);
    }

    #[test]
    fn test_accelerator_electorate_revoked_no_votes_do_not_block_majority() {
        let frontier_unix = 2_000_000;

        // PostSpork
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(24);
            seed_majority_from_revoked(&ctx, &m_store, project_id, frontier_unix - 100);
            run_accelerator_update(&mut ctx).unwrap();
            assert_eq!(project_status(&ctx, project_id), ACTIVE_STATUS);
        }

        // PreSpork
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
            let project_id = make_project_hash(25);
            seed_majority_from_revoked(&ctx, &m_store, project_id, frontier_unix - 100);
            run_accelerator_update(&mut ctx).unwrap();
            assert_eq!(project_status(&ctx, project_id), VOTING_STATUS);
        }
    }

    #[test]
    fn test_accelerator_electorate_phase_payout() {
        let frontier_unix = 2_000_000;
        let seed = |ctx: &AccountVmContextImpl,
                    m_store: &TestMomentumStore,
                    project_id: Hash,
                    phase_id: Hash| {
            seed_project(ctx, project_id, frontier_unix - 1000, ACTIVE_STATUS);
            seed_phase(
                ctx,
                phase_id,
                project_id,
                frontier_unix - 100,
                VOTING_STATUS,
            );
            let mut project = definition::get_project_entry(&*ctx.storage(), project_id).unwrap();
            project.phase_ids = vec![phase_id];
            project.save(&*ctx.storage());
            ctx.set_balance(ZNN_TOKEN_STANDARD, &BigInt::from(1000))
                .unwrap();
            ctx.set_balance(QSR_TOKEN_STANDARD, &BigInt::from(1000))
                .unwrap();
            m_store.set_pillars(make_active_pillars(8));
            seed_vote(ctx, phase_id, "p1", VOTE_YES);
            seed_vote(ctx, phase_id, "p2", VOTE_YES);
            seed_vote(ctx, phase_id, "revoked-a", VOTE_YES);
        };

        // PostSpork
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let (project_id, phase_id) = (make_project_hash(26), make_project_hash(27));
            seed(&ctx, &m_store, project_id, phase_id);
            let blocks = run_accelerator_update(&mut ctx).unwrap();
            let phase = definition::get_phase_entry(&*ctx.storage(), phase_id).unwrap();
            assert_eq!(phase.status, VOTING_STATUS);
            assert!(blocks.is_empty());
        }

        // PreSpork
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
            let (project_id, phase_id) = (make_project_hash(28), make_project_hash(29));
            seed(&ctx, &m_store, project_id, phase_id);
            let blocks = run_accelerator_update(&mut ctx).unwrap();
            let phase = definition::get_phase_entry(&*ctx.storage(), phase_id).unwrap();
            assert_eq!(phase.status, PAID_STATUS);
            assert_eq!(blocks.len(), 2);
        }
    }

    #[test]
    fn test_accelerator_electorate_active_votes_unaffected() {
        let frontier_unix = 2_000_000;
        let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
        let project_id = make_project_hash(30);
        seed_project(&ctx, project_id, frontier_unix - 100, VOTING_STATUS);
        m_store.set_pillars(make_active_pillars(8));
        seed_vote(&ctx, project_id, "p1", VOTE_YES);
        seed_vote(&ctx, project_id, "p2", VOTE_YES);
        seed_vote(&ctx, project_id, "p3", VOTE_YES);

        run_accelerator_update(&mut ctx).unwrap();
        assert_eq!(project_status(&ctx, project_id), ACTIVE_STATUS);
    }

    // === accelerator_final_tally_test.go ===

    #[test]
    fn test_accelerator_final_tally_post_spork_expired_window_passing_votes_activates() {
        let frontier_unix = 2_000_000;
        let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
        let project_id = make_project_hash(1);
        let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
        seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);

        m_store.set_pillars(make_active_pillars(3));
        seed_vote(&ctx, project_id, "p1", VOTE_YES);
        seed_vote(&ctx, project_id, "p2", VOTE_YES);
        seed_vote(&ctx, project_id, "p3", VOTE_YES);

        run_accelerator_update(&mut ctx).unwrap();

        let project = definition::get_project_entry(&*ctx.storage(), project_id).unwrap();
        assert_eq!(project.status, ACTIVE_STATUS);
        assert_eq!(project.last_update_timestamp, frontier_unix);
    }

    #[test]
    fn test_accelerator_final_tally_post_spork_expired_window_failing_votes_closes() {
        let frontier_unix = 2_000_000;
        let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
        let project_id = make_project_hash(2);
        let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
        seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);

        m_store.set_pillars(make_active_pillars(3));
        seed_vote(&ctx, project_id, "p1", VOTE_NO);
        seed_vote(&ctx, project_id, "p2", VOTE_NO);
        seed_vote(&ctx, project_id, "p3", VOTE_NO);

        run_accelerator_update(&mut ctx).unwrap();
        assert_eq!(project_status(&ctx, project_id), CLOSED_STATUS);
    }

    #[test]
    fn test_accelerator_final_tally_pre_spork_expired_window_closes_without_tally() {
        let frontier_unix = 2_000_000;
        let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
        let project_id = make_project_hash(3);
        let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
        seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);

        m_store.set_pillars(make_active_pillars(3));
        seed_vote(&ctx, project_id, "p1", VOTE_YES);
        seed_vote(&ctx, project_id, "p2", VOTE_YES);
        seed_vote(&ctx, project_id, "p3", VOTE_YES);

        run_accelerator_update(&mut ctx).unwrap();
        assert_eq!(project_status(&ctx, project_id), CLOSED_STATUS);
    }

    #[test]
    fn test_accelerator_final_tally_post_spork_vote_on_expired_project_rejected() {
        let frontier_unix = 2_000_000;
        let addr = stake_addr();

        // VoteByName
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(4);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByNameMethod {
                method_name: VOTE_BY_NAME_METHOD_NAME,
            };
            let mut send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_NAME_METHOD_NAME,
                    &[project_id.into(), AbiValue::from("p1"), VOTE_YES.into()],
                ),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            assert!(method
                .receive_block(&mut ctx, &mut send_block)
                .unwrap_err()
                .is_vm_error(VmError::DataNonExistent));
        }

        // VoteByProdAddress
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(5);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByProdAddressMethod {
                method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
            };
            let mut send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[project_id.into(), VOTE_YES.into()],
                ),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            assert!(method
                .receive_block(&mut ctx, &mut send_block)
                .unwrap_err()
                .is_vm_error(VmError::DataNonExistent));
        }
    }

    #[test]
    fn test_accelerator_final_tally_post_spork_vote_on_non_expired_project_accepted() {
        let frontier_unix = 2_000_000;
        let addr = stake_addr();

        // VoteByName
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(6);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD + 100;
            seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByNameMethod {
                method_name: VOTE_BY_NAME_METHOD_NAME,
            };
            let mut send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_NAME_METHOD_NAME,
                    &[project_id.into(), AbiValue::from("p1"), VOTE_YES.into()],
                ),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut send_block).unwrap();
        }

        // VoteByProdAddress
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(7);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD + 100;
            seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByProdAddressMethod {
                method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
            };
            let mut send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[project_id.into(), VOTE_YES.into()],
                ),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut send_block).unwrap();
        }
    }

    #[test]
    fn test_accelerator_final_tally_post_spork_vote_on_phase_id_not_affected() {
        let frontier_unix = 2_000_000;
        let addr = stake_addr();

        // VoteByName
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let (project_id, phase_id) = (make_project_hash(8), make_project_hash(9));
            let project_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            let phase_ts = frontier_unix - 100;
            seed_project(&ctx, project_id, project_ts, ACTIVE_STATUS);
            seed_phase(&ctx, phase_id, project_id, phase_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByNameMethod {
                method_name: VOTE_BY_NAME_METHOD_NAME,
            };
            let mut send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_NAME_METHOD_NAME,
                    &[phase_id.into(), AbiValue::from("p1"), VOTE_YES.into()],
                ),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut send_block).unwrap();
        }

        // VoteByProdAddress
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let (project_id, phase_id) = (make_project_hash(10), make_project_hash(11));
            let project_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            let phase_ts = frontier_unix - 100;
            seed_project(&ctx, project_id, project_ts, ACTIVE_STATUS);
            seed_phase(&ctx, phase_id, project_id, phase_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByProdAddressMethod {
                method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
            };
            let mut send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[phase_id.into(), VOTE_YES.into()],
                ),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut send_block).unwrap();
        }
    }

    #[test]
    fn test_accelerator_final_tally_pre_spork_vote_on_expired_project_accepted() {
        let frontier_unix = 2_000_000;
        let addr = stake_addr();

        // VoteByName
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
            let project_id = make_project_hash(12);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByNameMethod {
                method_name: VOTE_BY_NAME_METHOD_NAME,
            };
            let mut send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_NAME_METHOD_NAME,
                    &[project_id.into(), AbiValue::from("p1"), VOTE_YES.into()],
                ),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut send_block).unwrap();
        }

        // VoteByProdAddress
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
            let project_id = make_project_hash(13);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            seed_project(&ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByProdAddressMethod {
                method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
            };
            let mut send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[project_id.into(), VOTE_YES.into()],
                ),
                amount: BigInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &mut send_block).unwrap();
        }
    }
}
