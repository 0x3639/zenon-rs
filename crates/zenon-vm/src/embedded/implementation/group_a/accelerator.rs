//! Accelerator-Z embedded contract (`vm/embedded/implementation/accelerator.go`).
//!
//! 1:1 port of Go `IsAcceleratorRunning`, `CreateProjectMethod`, `AddPhaseMethod`,
//! `UpdateEmbeddedAcceleratorMethod`, and `UpdatePhaseMethod`, plus all unit tests from
//! `accelerator_electorate_test.go` and `accelerator_final_tally_test.go`.

use std::collections::HashSet;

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
use zenon_common::ascii::is_valid_project_url;
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::time::system_time_to_unix_secs;
use zenon_common::types::{Hash, ACCELERATOR_CONTRACT, QSR_TOKEN_STANDARD, ZNN_TOKEN_STANDARD};
use zenon_common::zdebug;
use zenon_nom::{AccountBlock, BLOCK_TYPE_CONTRACT_SEND};

use crate::embedded::implementation::common::check_and_perform_update;
use crate::embedded::{CalldataCheck, EmbeddedMethod};
use crate::error::{ExecError, ExecResult};
use crate::vm_context::EmbeddedVmCtx;

/// Fails with [`VmError::AcceleratorEnded`] once more than `params.accelerator_duration` seconds
/// have elapsed since the genesis momentum (`implementation.IsAcceleratorRunning`).
pub fn is_accelerator_running(ctx: &EmbeddedVmCtx<'_>) -> ExecResult<()> {
    let frontier_momentum = ctx
        .get_frontier_momentum()?
        .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
    let genesis_momentum = ctx.get_genesis_momentum();

    let genesis_unix = system_time_to_unix_secs(genesis_momentum.timestamp_time());
    let frontier_unix = system_time_to_unix_secs(frontier_momentum.timestamp_time());

    if genesis_unix.saturating_add(ctx.params().accelerator_duration) < frontier_unix {
        return Err(VmError::AcceleratorEnded.into());
    }
    Ok(())
}

fn check_meta_data_static(param: &AcceleratorParam) -> ExecResult<()> {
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
    if !is_valid_project_url(url_str) {
        return Err(VmError::ForbiddenParam.into());
    }
    let max_znn = I512::from_uint(PROJECT_ZNN_MAXIMUM_FUNDS.widen::<8>());
    let max_qsr = I512::from_uint(PROJECT_QSR_MAXIMUM_FUNDS.widen::<8>());
    if param.znn_funds_needed > max_znn || param.qsr_funds_needed > max_qsr {
        return Err(VmError::AcceleratorInvalidFunds.into());
    }
    Ok(())
}

/// The last phase of `project`, if it has any (go-zenon-v1 `accelerator.GetPhase`). One that is
/// missing rolls the call back, and one that can't be read stops it.
fn current_phase(ctx: &EmbeddedVmCtx<'_>, project: &Project) -> ExecResult<Option<Phase>> {
    let Some(&id) = project.phase_ids.last() else {
        return Ok(None);
    };
    definition::get_phase_entry(&ctx.storage(), id)
        .map(Some)
        .map_err(ExecError::from_revert_def)
}

fn check_received_funds(ctx: &EmbeddedVmCtx<'_>, project: &Project) -> ExecResult<bool> {
    let storage = ctx.storage();
    let mut znn_funds = project.znn_funds_needed;
    let mut qsr_funds = project.qsr_funds_needed;
    for &phase_id in &project.phase_ids {
        let phase =
            definition::get_phase_entry(&storage, phase_id).map_err(ExecError::from_revert_def)?;
        // Signed I512 subtraction preserves exact Go behavior when sum > project funds
        // (`docs/NUMERIC_BOUNDS.md` rows #100–#101).
        znn_funds = znn_funds
            .checked_sub(phase.znn_funds_needed)
            .ok_or_else(|| ExecError::vm_panic("accelerator received znn funds underflow"))?;
        qsr_funds = qsr_funds
            .checked_sub(phase.qsr_funds_needed)
            .ok_or_else(|| ExecError::vm_panic("accelerator received qsr funds underflow"))?;
    }
    Ok(znn_funds.is_zero() && qsr_funds.is_zero())
}

fn check_phase_funds(ctx: &EmbeddedVmCtx<'_>, project: &Project) -> ExecResult<()> {
    let storage = ctx.storage();
    let max_znn = I512::from_uint(PROJECT_ZNN_MAXIMUM_FUNDS.widen::<8>());
    let max_qsr = I512::from_uint(PROJECT_QSR_MAXIMUM_FUNDS.widen::<8>());

    let mut znn_phase_funds = I512::ZERO;
    for &phase_id in &project.phase_ids {
        let phase =
            definition::get_phase_entry(&storage, phase_id).map_err(ExecError::from_revert_def)?;
        if phase.znn_funds_needed > project.znn_funds_needed {
            return Err(VmError::AcceleratorInvalidFunds.into());
        }
        znn_phase_funds = znn_phase_funds
            .checked_add(phase.znn_funds_needed)
            .ok_or_else(|| ExecError::vm_panic("accelerator phase znn funds overflow"))?;
    }
    if znn_phase_funds > project.znn_funds_needed || project.znn_funds_needed > max_znn {
        return Err(VmError::AcceleratorInvalidFunds.into());
    }

    let mut qsr_phase_funds = I512::ZERO;
    for &phase_id in &project.phase_ids {
        let phase =
            definition::get_phase_entry(&storage, phase_id).map_err(ExecError::from_revert_def)?;
        if phase.qsr_funds_needed > project.qsr_funds_needed {
            return Err(VmError::AcceleratorInvalidFunds.into());
        }
        qsr_phase_funds = qsr_phase_funds
            .checked_add(phase.qsr_funds_needed)
            .ok_or_else(|| ExecError::vm_panic("accelerator phase qsr funds overflow"))?;
    }
    if qsr_phase_funds > project.qsr_funds_needed || project.qsr_funds_needed > max_qsr {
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
    fn unpack(&self, data: &[u8]) -> ExecResult<AcceleratorParam> {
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
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            qsr_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for CreateProjectMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        check_meta_data_static(&param)?;

        if block.token_standard != ZNN_TOKEN_STANDARD
            || block.amount != WireInt::from_u256(PROJECT_CREATION_AMOUNT)
        {
            return Err(VmError::InvalidTokenOrAmount.into());
        }

        let packed = ABI_ACCELERATOR
            .pack_method(
                self.method_name,
                &[
                    AbiValue::from(&param.name),
                    AbiValue::from(&param.description),
                    AbiValue::from(&param.url),
                    AbiValue::from(param.znn_funds_needed),
                    AbiValue::from(param.qsr_funds_needed),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        is_accelerator_running(ctx)?;

        let param = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;
        let frontier_momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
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

        project
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        VotableHash {
            id: send_block.hash,
            exists: true,
        }
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;

        zdebug!(target: targets::EMBEDDED, &format!("successfully create project: contract=accelerator project={:?}", project));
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
    pub fn fee(&self) -> ExecResult<U256> {
        Ok(U256::ZERO)
    }

    fn unpack(&self, data: &[u8]) -> ExecResult<AcceleratorParam> {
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
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            qsr_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for AddPhaseMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        check_meta_data_static(&param)?;

        let packed = ABI_ACCELERATOR
            .pack_method(
                self.method_name,
                &[
                    param.id.into(),
                    AbiValue::from(&param.name),
                    AbiValue::from(&param.description),
                    AbiValue::from(&param.url),
                    AbiValue::from(param.znn_funds_needed),
                    AbiValue::from(param.qsr_funds_needed),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        is_accelerator_running(ctx)?;

        let param = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;

        let mut project = definition::get_project_entry(&ctx.storage(), param.id)
            .map_err(ExecError::from_revert_def)?;
        if project.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }
        if project.status != ACTIVE_STATUS {
            return Err(VmError::PermissionDenied.into());
        }

        if current_phase(ctx, &project)?.is_some_and(|phase| phase.status != PAID_STATUS) {
            return Err(VmError::PermissionDenied.into());
        }

        let frontier_momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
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
        phase
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        project.phase_ids.push(phase.id);
        project.last_update_timestamp = frontier_unix;
        project
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        VotableHash {
            id: send_block.hash,
            exists: true,
        }
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;

        check_phase_funds(ctx, &project)?;

        zdebug!(target: targets::EMBEDDED, &format!("successfully created phase: contract=accelerator phase={:?}", phase));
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
    ctx: &EmbeddedVmCtx<'_>,
    id: Hash,
    electorate: &AcceleratorElectorate,
) -> ExecResult<bool> {
    let storage = ctx.storage();
    let breakdown = if ctx.is_dynamic_plasma_spork_enforced()? {
        definition::get_vote_breakdown_for_pillars(&storage, id, Some(&electorate.names))
            .map_err(ExecError::from_dwe_def)?
    } else {
        definition::get_vote_breakdown(&storage, id).map_err(ExecError::from_dwe_def)?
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

    zdebug!(target: targets::EMBEDDED, &format!("check accelerator votes: contract=accelerator votes={:?} status={}", breakdown, ok));
    Ok(ok)
}

/// `Update` embedded method for the Accelerator contract
/// (`implementation.UpdateEmbeddedAcceleratorMethod`).
#[derive(Debug, Clone, Copy)]
pub struct UpdateEmbeddedAcceleratorMethod {
    pub method_name: &'static str,
}

impl EmbeddedMethod for UpdateEmbeddedAcceleratorMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_w_withdraw)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        if ABI_ACCELERATOR
            .unpack_empty_method(self.method_name, &block.data)
            .is_err()
        {
            return Err(VmError::UnpackError.into());
        }
        if !block.amount.is_zero() {
            return Err(VmError::InvalidTokenOrAmount.into());
        }
        let packed = ABI_ACCELERATOR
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
        is_accelerator_running(ctx)?;
        check_and_perform_update(ctx)?;

        let project_list =
            definition::get_project_list(&ctx.storage()).map_err(ExecError::from_revert_def)?;

        let pillar_list = ctx.get_active_pillars()?;
        let electorate = AcceleratorElectorate::from_pillars(&pillar_list);

        let frontier_momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
        let frontier_unix = system_time_to_unix_secs(frontier_momentum.timestamp_time());

        let mut blocks = Vec::new();
        let mut znn_balance = ctx.get_balance(ZNN_TOKEN_STANDARD)?;
        let mut qsr_balance = ctx.get_balance(QSR_TOKEN_STANDARD)?;

        // Stable sort oldest current phase first (projects without phases sort at frontier_unix).
        let mut items = Vec::with_capacity(project_list.len());
        for project in project_list {
            let phase = current_phase(ctx, &project)?;
            items.push((project, phase));
        }
        items.sort_by_key(|(_, phase)| {
            phase
                .as_ref()
                .map_or(frontier_unix, |phase| phase.creation_timestamp)
        });

        let voting_period = ctx.params().accelerator_project_voting_period;
        let max_blocks = ctx.params().max_blocks_per_update;
        let dp_enforced = ctx.is_dynamic_plasma_spork_enforced()?;

        for (mut project, phase) in items {
            if project.status == VOTING_STATUS {
                if project.creation_timestamp.saturating_add(voting_period) >= frontier_unix {
                    let ok = check_accelerator_votes(ctx, project.id, &electorate)?;
                    zdebug!(target: targets::EMBEDDED, &format!("project in voting period: contract=accelerator project_id={} passed_votes={}", project.id, ok));
                    if ok {
                        project.status = ACTIVE_STATUS;
                        project.last_update_timestamp = frontier_unix;
                        project
                            .save(&mut ctx.storage_mut())
                            .map_err(ExecError::from_dwe_def)?;
                    }
                } else if dp_enforced {
                    let ok = check_accelerator_votes(ctx, project.id, &electorate)?;
                    zdebug!(target: targets::EMBEDDED, &format!("project voting period expired, final tally: contract=accelerator project_id={} passed_votes={}", project.id, ok));
                    if ok {
                        project.status = ACTIVE_STATUS;
                        project.last_update_timestamp = frontier_unix;
                    } else {
                        project.status = CLOSED_STATUS;
                    }
                    project
                        .save(&mut ctx.storage_mut())
                        .map_err(ExecError::from_dwe_def)?;
                } else {
                    project.status = CLOSED_STATUS;
                    project
                        .save(&mut ctx.storage_mut())
                        .map_err(ExecError::from_dwe_def)?;
                }
            } else if project.status == ACTIVE_STATUS {
                let Some(mut phase) = phase else {
                    continue;
                };
                if phase.status == VOTING_STATUS {
                    if check_accelerator_votes(ctx, phase.id, &electorate)?
                        && blocks.len() < max_blocks
                    {
                        match check_phase_funds(ctx, &project) {
                            Ok(()) => {}
                            Err(ExecError::Revert(VmError::AcceleratorInvalidFunds)) => continue,
                            Err(err) => return Err(err),
                        }
                        if phase.znn_funds_needed.is_negative()
                            || phase.qsr_funds_needed.is_negative()
                        {
                            continue;
                        }
                        let Some(phase_znn) = phase.znn_funds_needed.abs().try_narrow::<4>() else {
                            continue;
                        };
                        let Some(phase_qsr) = phase.qsr_funds_needed.abs().try_narrow::<4>() else {
                            continue;
                        };
                        if znn_balance < phase_znn {
                            continue;
                        }
                        if qsr_balance < phase_qsr {
                            continue;
                        }

                        let znn_block = AccountBlock {
                            address: ACCELERATOR_CONTRACT,
                            to_address: project.owner,
                            block_type: BLOCK_TYPE_CONTRACT_SEND,
                            amount: WireInt::from_u256(phase_znn),
                            token_standard: ZNN_TOKEN_STANDARD,
                            data: phase.id.bytes().to_vec(),
                            ..Default::default()
                        };
                        let qsr_block = AccountBlock {
                            address: ACCELERATOR_CONTRACT,
                            to_address: project.owner,
                            block_type: BLOCK_TYPE_CONTRACT_SEND,
                            amount: WireInt::from_u256(phase_qsr),
                            token_standard: QSR_TOKEN_STANDARD,
                            data: phase.id.bytes().to_vec(),
                            ..Default::default()
                        };

                        znn_balance = znn_balance.checked_sub(phase_znn).ok_or_else(|| {
                            ExecError::vm_panic("accelerator znn balance underflow")
                        })?;
                        blocks.push(znn_block);

                        qsr_balance = qsr_balance.checked_sub(phase_qsr).ok_or_else(|| {
                            ExecError::vm_panic("accelerator qsr balance underflow")
                        })?;
                        blocks.push(qsr_block);

                        phase.status = PAID_STATUS;
                        phase.accepted_timestamp = frontier_unix;
                        phase
                            .save(&mut ctx.storage_mut())
                            .map_err(ExecError::from_dwe_def)?;

                        project.last_update_timestamp = frontier_unix;
                        if check_received_funds(ctx, &project)? {
                            project.status = COMPLETED_STATUS;
                        }
                        project
                            .save(&mut ctx.storage_mut())
                            .map_err(ExecError::from_dwe_def)?;

                        zdebug!(target: targets::EMBEDDED, &format!("finishing and paying phase: contract=accelerator project_id={} phase_id={} znn_amount={} qsr_amount={}", project.id, phase.id, phase.znn_funds_needed, phase.qsr_funds_needed));
                    } else {
                        zdebug!(target: targets::EMBEDDED, &format!("not enough votes to finish phase: contract=accelerator project_id={} phase_id={}", project.id, phase.id));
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
    fn unpack(&self, data: &[u8]) -> ExecResult<AcceleratorParam> {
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
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
            qsr_funds_needed: vals
                .next()
                .ok_or(VmError::UnpackError)?
                .into_i512()
                .map_err(|_| VmError::UnpackError)?,
        })
    }
}

impl EmbeddedMethod for UpdatePhaseMethod {
    fn get_plasma(&self, plasma_table: &PlasmaTable) -> ExecResult<u64> {
        Ok(plasma_table.embedded_simple)
    }

    fn validate_send_block(
        &self,
        block: &AccountBlock,
        _params: &ProtocolParams,
    ) -> ExecResult<CalldataCheck> {
        let param = self.unpack(&block.data)?;
        check_meta_data_static(&param)?;

        let packed = ABI_ACCELERATOR
            .pack_method(
                self.method_name,
                &[
                    param.id.into(),
                    AbiValue::from(&param.name),
                    AbiValue::from(&param.description),
                    AbiValue::from(&param.url),
                    AbiValue::from(param.znn_funds_needed),
                    AbiValue::from(param.qsr_funds_needed),
                ],
            )
            .map_err(ExecError::from_dwe_abi)?;
        Ok(CalldataCheck::compare(&block.data, packed))
    }

    fn receive_block(
        &self,
        ctx: &mut EmbeddedVmCtx<'_>,
        send_block: &AccountBlock,
    ) -> ExecResult<Vec<AccountBlock>> {
        self.validate_send_block(send_block, ctx.params())?;
        is_accelerator_running(ctx)?;

        let param = self
            .unpack(&send_block.data)
            .map_err(|e| ExecError::vm_panic(e.to_string()))?;

        let mut project = definition::get_project_entry(&ctx.storage(), param.id)
            .map_err(ExecError::from_revert_def)?;
        if project.owner != send_block.address {
            return Err(VmError::PermissionDenied.into());
        }

        let phase = current_phase(ctx, &project)?.ok_or(VmError::DataNonExistent)?;
        if phase.status != VOTING_STATUS {
            return Err(VmError::PermissionDenied.into());
        }

        let frontier_momentum = ctx
            .get_frontier_momentum()?
            .ok_or_else(|| ExecError::vm_panic("frontier momentum missing"))?;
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
        new_phase
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        if let Some(last) = project.phase_ids.last_mut() {
            *last = new_phase.id;
        }
        project
            .save(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        check_phase_funds(ctx, &project)?;

        // Reset votes on the replaced phase.
        let votes = definition::get_all_pillar_votes(&ctx.storage(), phase.id)
            .map_err(ExecError::from_dwe_def)?;
        for vote in votes {
            zdebug!(target: targets::EMBEDDED, &format!("delete pillar vote due to phase update: contract=accelerator old_pillar_vote={:?}", vote));
            vote.delete(&mut ctx.storage_mut())
                .map_err(ExecError::from_dwe_def)?;
        }

        // Remove previous hash from votable hashes and register the new one.
        VotableHash {
            id: phase.id,
            exists: true,
        }
        .delete(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;
        zdebug!(target: targets::EMBEDDED, &format!("delete phase hash due to phase update: contract=accelerator old_phase_hash={}", phase.id));

        VotableHash {
            id: send_block.hash,
            exists: true,
        }
        .save(&mut ctx.storage_mut())
        .map_err(ExecError::from_dwe_def)?;

        phase
            .delete(&mut ctx.storage_mut())
            .map_err(ExecError::from_dwe_def)?;

        zdebug!(target: targets::EMBEDDED, &format!("successfully updated phase: contract=accelerator old_phase={:?} new_phase={:?}", phase, new_phase));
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
    use zenon_common::storage::KvWrite;
    use zenon_common::types::{Address, HASH_SIZE};

    use super::*;
    use crate::embedded::implementation::common::{VoteByNameMethod, VoteByProdAddressMethod};
    use crate::embedded::implementation::group_a::test_support::{
        make_test_env, TestMomentumStore,
    };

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
            amount: I512::from_u64(100),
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
    ) -> (EmbeddedVmCtx<'static>, Arc<TestMomentumStore>) {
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

    fn seed_project(ctx: &mut EmbeddedVmCtx<'_>, id: Hash, creation_ts: i64, status: u8) {
        Project {
            id,
            owner: stake_addr(),
            name: GoString::from("test-project"),
            description: GoString::from("test"),
            url: GoString::from("https://example.com"),
            znn_funds_needed: I512::from_u64(100),
            qsr_funds_needed: I512::from_u64(100),
            creation_timestamp: creation_ts,
            last_update_timestamp: 0,
            status,
            phase_ids: Vec::new(),
        }
        .save(&mut ctx.storage_mut())
        .unwrap();

        VotableHash { id, exists: true }
            .save(&mut ctx.storage_mut())
            .unwrap();
    }

    fn seed_phase(
        ctx: &mut EmbeddedVmCtx<'_>,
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
            znn_funds_needed: I512::from_u64(50),
            qsr_funds_needed: I512::from_u64(50),
            creation_timestamp: creation_ts,
            accepted_timestamp: 0,
            status,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();

        VotableHash { id, exists: true }
            .save(&mut ctx.storage_mut())
            .unwrap();
    }

    fn seed_vote(ctx: &mut EmbeddedVmCtx<'_>, id: Hash, pillar_name: &str, vote: u8) {
        PillarVote {
            id,
            name: GoString::from(pillar_name),
            vote,
        }
        .save(&mut ctx.storage_mut())
        .unwrap();
    }

    fn run_accelerator_update(ctx: &mut EmbeddedVmCtx<'_>) -> ExecResult<Vec<AccountBlock>> {
        let method = UpdateEmbeddedAcceleratorMethod {
            method_name: UPDATE_METHOD_NAME,
        };
        let send_block = AccountBlock {
            address: stake_addr(),
            to_address: ACCELERATOR_CONTRACT,
            data: ABI_ACCELERATOR.pack_method_panic(UPDATE_METHOD_NAME, &[]),
            amount: WireInt::ZERO,
            ..Default::default()
        };
        method.receive_block(ctx, &send_block)
    }

    fn seed_turnout_from_revoked(
        ctx: &mut EmbeddedVmCtx<'_>,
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
        ctx: &mut EmbeddedVmCtx<'_>,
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

    fn project_status(ctx: &EmbeddedVmCtx<'_>, project_id: Hash) -> u8 {
        definition::get_project_entry(&ctx.storage(), project_id)
            .unwrap()
            .status
    }

    /// What go-zenon-v1 does with the state no call leaves behind: a phase that is missing rolls
    /// the update back, one that does not decode stops it. That is so for closed projects too.
    #[test]
    fn update_does_not_skip_a_phase_it_can_not_read() {
        let frontier_unix = 2_000_000;
        for status in [ACTIVE_STATUS, CLOSED_STATUS] {
            let (mut ctx, _) = new_final_tally_env(frontier_unix, true);
            let (project_id, phase_id) = (make_project_hash(1), make_project_hash(9));
            seed_project(&mut ctx, project_id, frontier_unix - 1000, status);
            let mut project = definition::get_project_entry(&ctx.storage(), project_id).unwrap();
            project.phase_ids = vec![phase_id];
            project.save(&mut ctx.storage_mut()).unwrap();
            assert!(run_accelerator_update(&mut ctx)
                .unwrap_err()
                .is_vm_error(VmError::DataNonExistent));

            // The attempt above has set the time of the last update.
            let (mut ctx, _) = new_final_tally_env(frontier_unix, true);
            project.save(&mut ctx.storage_mut()).unwrap();
            seed_phase(&mut ctx, phase_id, project_id, 1, VOTING_STATUS);
            let key = definition::get_phase_entry(&ctx.storage(), phase_id)
                .unwrap()
                .key();
            ctx.storage_mut().put(&key, b"not a phase").unwrap();
            assert!(run_accelerator_update(&mut ctx)
                .unwrap_err()
                .is_vm_run_panic());
        }
    }

    // === accelerator_electorate_test.go ===

    #[test]
    fn test_accelerator_electorate_post_spork_revoked_vote_does_not_count_toward_turnout() {
        let frontier_unix = 2_000_000;

        // InWindow
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(21);
            seed_turnout_from_revoked(&mut ctx, &m_store, project_id, frontier_unix - 100);
            run_accelerator_update(&mut ctx).unwrap();
            assert_eq!(project_status(&ctx, project_id), VOTING_STATUS);
        }

        // ExpiredWindowFinalTally
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(22);
            seed_turnout_from_revoked(
                &mut ctx,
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
        seed_turnout_from_revoked(&mut ctx, &m_store, project_id, frontier_unix - 100);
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
            seed_majority_from_revoked(&mut ctx, &m_store, project_id, frontier_unix - 100);
            run_accelerator_update(&mut ctx).unwrap();
            assert_eq!(project_status(&ctx, project_id), ACTIVE_STATUS);
        }

        // PreSpork
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
            let project_id = make_project_hash(25);
            seed_majority_from_revoked(&mut ctx, &m_store, project_id, frontier_unix - 100);
            run_accelerator_update(&mut ctx).unwrap();
            assert_eq!(project_status(&ctx, project_id), VOTING_STATUS);
        }
    }

    #[test]
    fn test_accelerator_electorate_phase_payout() {
        let frontier_unix = 2_000_000;
        let seed = |ctx: &mut EmbeddedVmCtx<'_>,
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
            let mut project = definition::get_project_entry(&ctx.storage(), project_id).unwrap();
            project.phase_ids = vec![phase_id];
            project.save(&mut ctx.storage_mut()).unwrap();
            ctx.set_balance(ZNN_TOKEN_STANDARD, U256::from_u64(1000))
                .unwrap();
            ctx.set_balance(QSR_TOKEN_STANDARD, U256::from_u64(1000))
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
            seed(&mut ctx, &m_store, project_id, phase_id);
            let blocks = run_accelerator_update(&mut ctx).unwrap();
            let phase = definition::get_phase_entry(&ctx.storage(), phase_id).unwrap();
            assert_eq!(phase.status, VOTING_STATUS);
            assert!(blocks.is_empty());
        }

        // PreSpork
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
            let (project_id, phase_id) = (make_project_hash(28), make_project_hash(29));
            seed(&mut ctx, &m_store, project_id, phase_id);
            let blocks = run_accelerator_update(&mut ctx).unwrap();
            let phase = definition::get_phase_entry(&ctx.storage(), phase_id).unwrap();
            assert_eq!(phase.status, PAID_STATUS);
            assert_eq!(blocks.len(), 2);
        }
    }

    #[test]
    fn test_accelerator_electorate_active_votes_unaffected() {
        let frontier_unix = 2_000_000;
        let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
        let project_id = make_project_hash(30);
        seed_project(&mut ctx, project_id, frontier_unix - 100, VOTING_STATUS);
        m_store.set_pillars(make_active_pillars(8));
        seed_vote(&mut ctx, project_id, "p1", VOTE_YES);
        seed_vote(&mut ctx, project_id, "p2", VOTE_YES);
        seed_vote(&mut ctx, project_id, "p3", VOTE_YES);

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
        seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);

        m_store.set_pillars(make_active_pillars(3));
        seed_vote(&mut ctx, project_id, "p1", VOTE_YES);
        seed_vote(&mut ctx, project_id, "p2", VOTE_YES);
        seed_vote(&mut ctx, project_id, "p3", VOTE_YES);

        run_accelerator_update(&mut ctx).unwrap();

        let project = definition::get_project_entry(&ctx.storage(), project_id).unwrap();
        assert_eq!(project.status, ACTIVE_STATUS);
        assert_eq!(project.last_update_timestamp, frontier_unix);
    }

    #[test]
    fn test_accelerator_final_tally_post_spork_expired_window_failing_votes_closes() {
        let frontier_unix = 2_000_000;
        let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
        let project_id = make_project_hash(2);
        let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
        seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);

        m_store.set_pillars(make_active_pillars(3));
        seed_vote(&mut ctx, project_id, "p1", VOTE_NO);
        seed_vote(&mut ctx, project_id, "p2", VOTE_NO);
        seed_vote(&mut ctx, project_id, "p3", VOTE_NO);

        run_accelerator_update(&mut ctx).unwrap();
        assert_eq!(project_status(&ctx, project_id), CLOSED_STATUS);
    }

    #[test]
    fn test_accelerator_final_tally_pre_spork_expired_window_closes_without_tally() {
        let frontier_unix = 2_000_000;
        let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
        let project_id = make_project_hash(3);
        let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
        seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);

        m_store.set_pillars(make_active_pillars(3));
        seed_vote(&mut ctx, project_id, "p1", VOTE_YES);
        seed_vote(&mut ctx, project_id, "p2", VOTE_YES);
        seed_vote(&mut ctx, project_id, "p3", VOTE_YES);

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
            seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByNameMethod {
                method_name: VOTE_BY_NAME_METHOD_NAME,
            };
            let send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_NAME_METHOD_NAME,
                    &[project_id.into(), AbiValue::from("p1"), VOTE_YES.into()],
                ),
                amount: WireInt::ZERO,
                ..Default::default()
            };
            assert!(method
                .receive_block(&mut ctx, &send_block)
                .unwrap_err()
                .is_vm_error(VmError::DataNonExistent));
        }

        // VoteByProdAddress
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(5);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByProdAddressMethod {
                method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
            };
            let send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[project_id.into(), VOTE_YES.into()],
                ),
                amount: WireInt::ZERO,
                ..Default::default()
            };
            assert!(method
                .receive_block(&mut ctx, &send_block)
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
            seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByNameMethod {
                method_name: VOTE_BY_NAME_METHOD_NAME,
            };
            let send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_NAME_METHOD_NAME,
                    &[project_id.into(), AbiValue::from("p1"), VOTE_YES.into()],
                ),
                amount: WireInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &send_block).unwrap();
        }

        // VoteByProdAddress
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let project_id = make_project_hash(7);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD + 100;
            seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByProdAddressMethod {
                method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
            };
            let send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[project_id.into(), VOTE_YES.into()],
                ),
                amount: WireInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &send_block).unwrap();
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
            seed_project(&mut ctx, project_id, project_ts, ACTIVE_STATUS);
            seed_phase(&mut ctx, phase_id, project_id, phase_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByNameMethod {
                method_name: VOTE_BY_NAME_METHOD_NAME,
            };
            let send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_NAME_METHOD_NAME,
                    &[phase_id.into(), AbiValue::from("p1"), VOTE_YES.into()],
                ),
                amount: WireInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &send_block).unwrap();
        }

        // VoteByProdAddress
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, true);
            let (project_id, phase_id) = (make_project_hash(10), make_project_hash(11));
            let project_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            let phase_ts = frontier_unix - 100;
            seed_project(&mut ctx, project_id, project_ts, ACTIVE_STATUS);
            seed_phase(&mut ctx, phase_id, project_id, phase_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByProdAddressMethod {
                method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
            };
            let send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[phase_id.into(), VOTE_YES.into()],
                ),
                amount: WireInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &send_block).unwrap();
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
            seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByNameMethod {
                method_name: VOTE_BY_NAME_METHOD_NAME,
            };
            let send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_NAME_METHOD_NAME,
                    &[project_id.into(), AbiValue::from("p1"), VOTE_YES.into()],
                ),
                amount: WireInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &send_block).unwrap();
        }

        // VoteByProdAddress
        {
            let (mut ctx, m_store) = new_final_tally_env(frontier_unix, false);
            let project_id = make_project_hash(13);
            let creation_ts = frontier_unix - ACCELERATOR_PROJECT_VOTING_PERIOD - 1;
            seed_project(&mut ctx, project_id, creation_ts, VOTING_STATUS);
            m_store.set_pillars(vec![make_test_pillar("p1", addr, addr)]);

            let method = VoteByProdAddressMethod {
                method_name: VOTE_BY_PROD_ADDRESS_METHOD_NAME,
            };
            let send_block = AccountBlock {
                address: addr,
                to_address: ACCELERATOR_CONTRACT,
                data: ABI_COMMON.pack_method_panic(
                    VOTE_BY_PROD_ADDRESS_METHOD_NAME,
                    &[project_id.into(), VOTE_YES.into()],
                ),
                amount: WireInt::ZERO,
                ..Default::default()
            };
            method.receive_block(&mut ctx, &send_block).unwrap();
        }
    }
}
