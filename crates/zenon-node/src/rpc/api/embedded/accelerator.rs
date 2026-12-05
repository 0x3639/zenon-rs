//! `"embedded.accelerator"` JSON-RPC namespace (`rpc/api/embedded/accelerator.go`).

use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::constants::ERR_DATA_NON_EXISTENT;
use zenon_abi::definition::{
    get_phase_entry, get_pillar_vote, get_project_entry, get_project_list, get_vote_breakdown,
    DefinitionError, Phase as DefPhase, PillarVote, Project as DefProject, VoteBreakdown,
};
use zenon_common::math::WireInt;

use zenon_common::bytes::string_to_wire_int;
use zenon_common::types::{Address, Hash, ACCELERATOR_CONTRACT};

use crate::rpc::api::embedded::shared::check_pillar_name;
use crate::rpc::api::errors::{err_list_param_too_big, err_page_size_param_too_big};
use crate::rpc::api::utils::{
    get_range, ChainFrontier, FrontierContext, FrontierSource, ToWire, RPC_MAX_PAGE_SIZE,
};
use crate::rpc::server::{check_max_args, decode_arg, RpcCallError, RpcService, ServiceBuilder};
use crate::zenon::Zenon;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phase {
    pub phase: DefPhase,
    pub votes: VoteBreakdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub id: Hash,
    pub owner: Address,
    pub name: String,
    pub description: String,
    pub url: String,
    pub znn_funds_needed: WireInt,
    pub qsr_funds_needed: WireInt,
    pub creation_timestamp: i64,
    pub last_update_timestamp: i64,
    pub status: u8,
    pub phase_ids: Vec<Hash>,
    pub votes: VoteBreakdown,
    pub phases: Vec<Option<Phase>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectMarshal {
    #[serde(default)]
    pub id: Hash,
    #[serde(default)]
    pub owner: Address,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub url: String,
    #[serde(rename = "znnFundsNeeded", default)]
    pub znn_funds_needed: String,
    #[serde(rename = "qsrFundsNeeded", default)]
    pub qsr_funds_needed: String,
    #[serde(rename = "creationTimestamp", default)]
    pub creation_timestamp: i64,
    #[serde(rename = "lastUpdateTimestamp", default)]
    pub last_update_timestamp: i64,
    #[serde(default)]
    pub status: u8,
    #[serde(rename = "phaseIds", default)]
    pub phase_ids: Vec<Hash>,
    #[serde(default)]
    pub votes: Option<VoteBreakdown>,
    #[serde(default)]
    pub phases: Vec<Option<Phase>>,
}

impl Serialize for Project {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ProjectMarshal {
            id: self.id,
            owner: self.owner,
            name: self.name.clone(),
            description: self.description.clone(),
            url: self.url.clone(),
            znn_funds_needed: self.znn_funds_needed.to_string(),
            qsr_funds_needed: self.qsr_funds_needed.to_string(),
            creation_timestamp: self.creation_timestamp,
            last_update_timestamp: self.last_update_timestamp,
            status: self.status,
            phase_ids: self.phase_ids.clone(),
            votes: Some(self.votes),
            phases: self.phases.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Project {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = ProjectMarshal::deserialize(deserializer)?;
        Ok(Self {
            id: aux.id,
            owner: aux.owner,
            name: aux.name,
            description: aux.description,
            url: aux.url,
            znn_funds_needed: string_to_wire_int(&aux.znn_funds_needed),
            qsr_funds_needed: string_to_wire_int(&aux.qsr_funds_needed),
            creation_timestamp: aux.creation_timestamp,
            last_update_timestamp: aux.last_update_timestamp,
            status: aux.status,
            phase_ids: aux.phase_ids,
            votes: aux.votes.unwrap_or(VoteBreakdown {
                id: aux.id,
                yes: 0,
                no: 0,
                total: 0,
            }),
            phases: aux.phases,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectList {
    pub count: usize,
    pub list: Vec<Project>,
}

/// Implements the `"embedded.accelerator"` JSON-RPC namespace.
#[derive(Clone)]
pub struct AcceleratorApi {
    source: Arc<dyn FrontierSource>,
}

impl AcceleratorApi {
    pub fn new(z: &Arc<dyn Zenon>) -> Self {
        Self {
            source: ChainFrontier::new(z.chain(), z.params()),
        }
    }

    #[cfg(test)]
    pub(super) fn from_source(source: Arc<dyn FrontierSource>) -> Self {
        Self { source }
    }

    fn to_project(
        &self,
        ctx: &FrontierContext,
        abi_project: &DefProject,
    ) -> Result<Project, RpcCallError> {
        let storage = ctx.storage();
        let mut phases = Vec::with_capacity(abi_project.phase_ids.len());
        for &id in &abi_project.phase_ids {
            match get_phase_entry(&*storage, id) {
                Ok(phase) => {
                    let votes = get_vote_breakdown(&*storage, phase.id)
                        .map_err(RpcCallError::from_display)?;
                    phases.push(Some(Phase { phase, votes }));
                }
                Err(_) => phases.push(None),
            }
        }
        Ok(Project {
            id: abi_project.id,
            owner: abi_project.owner,
            name: abi_project.name.to_string_lossy().into_owned(),
            description: abi_project.description.to_string_lossy().into_owned(),
            url: abi_project.url.to_string_lossy().into_owned(),
            znn_funds_needed: abi_project.znn_funds_needed.to_wire(),
            qsr_funds_needed: abi_project.qsr_funds_needed.to_wire(),
            creation_timestamp: abi_project.creation_timestamp,
            last_update_timestamp: abi_project.last_update_timestamp,
            status: abi_project.status,
            phase_ids: abi_project.phase_ids.clone(),
            votes: get_vote_breakdown(&*storage, abi_project.id)
                .map_err(RpcCallError::from_display)?,
            phases,
        })
    }

    pub fn get_all(&self, page_index: u32, page_size: u32) -> Result<ProjectList, RpcCallError> {
        if page_size > RPC_MAX_PAGE_SIZE {
            return Err(err_page_size_param_too_big().into());
        }
        let (_, ctx) = self.source.frontier_context(ACCELERATOR_CONTRACT)?;
        let mut projects = get_project_list(&*ctx.storage()).map_err(RpcCallError::from_display)?;
        // Stable sort descending by last_update_timestamp.
        projects.sort_by_key(|a| std::cmp::Reverse(a.last_update_timestamp));

        let count = projects.len();
        let (start, end) = get_range(page_index, page_size, count as u32);
        let list = projects[start..end]
            .iter()
            .map(|p| self.to_project(&ctx, p))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ProjectList { count, list })
    }

    pub fn get_project_by_id(&self, id: Hash) -> Result<Project, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(ACCELERATOR_CONTRACT)?;
        let project = get_project_entry(&*ctx.storage(), id).map_err(RpcCallError::from_display)?;
        self.to_project(&ctx, &project)
    }

    pub fn get_phase_by_id(&self, id: Hash) -> Result<Phase, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(ACCELERATOR_CONTRACT)?;
        let phase = get_phase_entry(&*ctx.storage(), id).map_err(RpcCallError::from_display)?;
        let votes =
            get_vote_breakdown(&*ctx.storage(), phase.id).map_err(RpcCallError::from_display)?;
        Ok(Phase { phase, votes })
    }

    pub fn get_vote_breakdown(&self, id: Hash) -> Result<VoteBreakdown, RpcCallError> {
        let (_, ctx) = self.source.frontier_context(ACCELERATOR_CONTRACT)?;
        get_vote_breakdown(&*ctx.storage(), id).map_err(RpcCallError::from_display)
    }

    pub fn get_pillar_votes(
        &self,
        name: &str,
        hashes: &[Hash],
    ) -> Result<Vec<Option<PillarVote>>, RpcCallError> {
        check_pillar_name(name)?;
        if hashes.len() > RPC_MAX_PAGE_SIZE as usize {
            return Err(err_list_param_too_big().into());
        }
        let (_, ctx) = self.source.frontier_context(ACCELERATOR_CONTRACT)?;
        let storage = ctx.storage();
        let mut result = Vec::with_capacity(hashes.len());
        for &hash in hashes {
            match get_pillar_vote(&*storage, hash, name) {
                Ok(vote) => result.push(Some(vote)),
                Err(DefinitionError::Vm(ERR_DATA_NON_EXISTENT)) => result.push(None),
                Err(e) => return Err(RpcCallError::from_display(e)),
            }
        }
        Ok(result)
    }
}

impl RpcService for AcceleratorApi {
    fn register(&self, builder: &mut ServiceBuilder) {
        let api = self.clone();
        builder.method_inline("getAll", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let page_index: u32 = decode_arg(&args, 0)?;
            let page_size: u32 = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(api.get_all(page_index, page_size)?)?)
        });

        let api = self.clone();
        builder.method_inline("getProjectById", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let id: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_project_by_id(id)?)?)
        });

        let api = self.clone();
        builder.method_inline("getPhaseById", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let id: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_phase_by_id(id)?)?)
        });

        let api = self.clone();
        builder.method_inline("getVoteBreakdown", move |_ctx, args| {
            check_max_args(&args, 1)?;
            let id: Hash = decode_arg(&args, 0)?;
            Ok(serde_json::to_value(api.get_vote_breakdown(id)?)?)
        });

        let api = self.clone();
        builder.method_inline("getPillarVotes", move |_ctx, args| {
            check_max_args(&args, 2)?;
            let name: String = decode_arg(&args, 0)?;
            let hashes: Vec<Hash> = decode_arg(&args, 1)?;
            Ok(serde_json::to_value(api.get_pillar_votes(&name, &hashes)?)?)
        });
    }
}
