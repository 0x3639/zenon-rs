//! Accelerator-Z embedded-contract ABI, project/phase storage types, and historical prefixes (12, 13).
//!
//! 1:1 port of Go `vm/embedded/definition/accelerator.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::errors::deal_with_err;
use zenon_common::math::I512;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, Hash};

use crate::abi::{AbiContract, GoString};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::macros::{key_with_prefix, scan_prefix_panic};
use super::serde_helpers::{bigint_number, bigint_string};

pub const VOTING_STATUS: u8 = 0;
pub const ACTIVE_STATUS: u8 = 1;
pub const PAID_STATUS: u8 = 2;
pub const CLOSED_STATUS: u8 = 3;
pub const COMPLETED_STATUS: u8 = 4;

pub const JSON_ACCELERATOR: &str = r#"[
	{"type":"function","name":"Update","inputs":[]},
	{"type":"function","name":"Donate","inputs":[]},
	{"type":"function","name":"CreateProject","inputs":[{"name":"name","type":"string"},{"name":"description","type":"string"},{"name":"url","type":"string"},{"name":"znnFundsNeeded","type":"uint256"},{"name":"qsrFundsNeeded","type":"uint256"}]},
	{"type":"function","name":"AddPhase","inputs":[{"name":"id","type":"hash"},{"name":"name","type":"string"},{"name":"description","type":"string"},{"name":"url","type":"string"},{"name":"znnFundsNeeded","type":"uint256"},{"name":"qsrFundsNeeded","type":"uint256"}]},
	{"type":"function","name":"UpdatePhase","inputs":[{"name":"id","type":"hash"},{"name":"name","type":"string"},{"name":"description","type":"string"},{"name":"url","type":"string"},{"name":"znnFundsNeeded","type":"uint256"},{"name":"qsrFundsNeeded","type":"uint256"}]},
	{"type":"function","name":"VoteByName","inputs":[{"name":"id","type":"hash"},{"name":"name","type":"string"},{"name":"vote","type":"uint8"}]},
	{"type":"function","name":"VoteByProdAddress","inputs":[{"name":"id","type":"hash"},{"name":"vote","type":"uint8"}]},
	{"type":"variable","name":"project","inputs":[{"name":"id","type":"hash"},{"name":"owner","type":"address"},{"name":"name","type":"string"},{"name":"description","type":"string"},{"name":"url","type":"string"},{"name":"znnFundsNeeded","type":"uint256"},{"name":"qsrFundsNeeded","type":"uint256"},{"name":"creationTimestamp","type":"int64"},{"name":"lastUpdateTimestamp","type":"int64"},{"name":"status","type":"uint8"},{"name":"phaseIds","type":"hash[]"}]},
	{"type":"variable","name":"phase","inputs":[{"name":"id","type":"hash"},{"name":"projectId","type":"hash"},{"name":"name","type":"string"},{"name":"description","type":"string"},{"name":"url","type":"string"},{"name":"znnFundsNeeded","type":"uint256"},{"name":"qsrFundsNeeded","type":"uint256"},{"name":"creationTimestamp","type":"int64"},{"name":"acceptedTimestamp","type":"int64"},{"name":"status","type":"uint8"}]}
]"#;

pub const CREATE_PROJECT_METHOD_NAME: &str = "CreateProject";
pub const ADD_PHASE_METHOD_NAME: &str = "AddPhase";
pub const UPDATE_PHASE_METHOD_NAME: &str = "UpdatePhase";
pub const PROJECT_VARIABLE_NAME: &str = "project";
pub const PHASE_VARIABLE_NAME: &str = "phase";

/// Historical on-chain storage key prefixes (`12` and `13`; must never change).
pub const PROJECT_KEY_PREFIX: u8 = 12;
pub const PHASE_KEY_PREFIX: u8 = 13;

pub static ABI_ACCELERATOR: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_ACCELERATOR));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceleratorParam {
    pub id: Hash,
    pub name: GoString,
    pub description: GoString,
    pub url: GoString,
    pub znn_funds_needed: I512,
    pub qsr_funds_needed: I512,
}

impl AcceleratorParam {
    pub fn unpack_create_project(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_ACCELERATOR
            .unpack_method(CREATE_PROJECT_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: Hash::ZERO,
            name: abi_next!(vals),
            description: abi_next!(vals),
            url: abi_next!(vals),
            znn_funds_needed: abi_next!(vals),
            qsr_funds_needed: abi_next!(vals),
        })
    }

    pub fn pack_create_project(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_ACCELERATOR.pack_method(
            CREATE_PROJECT_METHOD_NAME,
            abi_vals![
                self.name,
                self.description,
                self.url,
                self.znn_funds_needed,
                self.qsr_funds_needed
            ],
        )?)
    }

    pub fn unpack_phase_method(method: &str, input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_ACCELERATOR.unpack_method(method, input)?.into_iter();
        Ok(Self {
            id: abi_next!(vals),
            name: abi_next!(vals),
            description: abi_next!(vals),
            url: abi_next!(vals),
            znn_funds_needed: abi_next!(vals),
            qsr_funds_needed: abi_next!(vals),
        })
    }

    pub fn pack_phase_method(&self, method: &str) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_ACCELERATOR.pack_method(
            method,
            abi_vals![
                self.id,
                self.name,
                self.description,
                self.url,
                self.znn_funds_needed,
                self.qsr_funds_needed
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "owner")]
    pub owner: Address,
    #[serde(rename = "name")]
    pub name: GoString,
    #[serde(rename = "description")]
    pub description: GoString,
    #[serde(rename = "url")]
    pub url: GoString,
    #[serde(rename = "znnFundsNeeded", with = "bigint_number")]
    pub znn_funds_needed: I512,
    #[serde(rename = "qsrFundsNeeded", with = "bigint_number")]
    pub qsr_funds_needed: I512,
    #[serde(rename = "creationTimestamp")]
    pub creation_timestamp: i64,
    #[serde(rename = "lastUpdateTimestamp")]
    pub last_update_timestamp: i64,
    #[serde(rename = "status")]
    pub status: u8,
    #[serde(rename = "PhaseIds")]
    pub phase_ids: Vec<Hash>,
}

impl Project {
    pub fn key(&self) -> Vec<u8> {
        key_with_prefix(PROJECT_KEY_PREFIX, &[self.id.bytes()])
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_ACCELERATOR.pack_variable_panic(
            PROJECT_VARIABLE_NAME,
            abi_vals![
                self.id,
                self.owner,
                self.name,
                self.description,
                self.url,
                self.znn_funds_needed,
                self.qsr_funds_needed,
                self.creation_timestamp,
                self.last_update_timestamp,
                self.status,
                self.phase_ids
            ],
        )
    }

    pub fn save(&self, db: &mut dyn KvWrite) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }

    pub fn delete(&self, db: &mut dyn KvWrite) {
        deal_with_err(db.delete(&self.key()));
    }

    pub fn get_current_phase(&self, db: &dyn KvRead) -> Result<Phase, DefinitionError> {
        self.phase_ids
            .last()
            .copied()
            .ok_or_else(|| DefinitionError::from(VmError::DataNonExistent))
            .and_then(|last_id| get_phase_entry(db, last_id))
    }
}

fn parse_project(data: &[u8]) -> Project {
    let mut vals = ABI_ACCELERATOR
        .unpack_variable_panic(PROJECT_VARIABLE_NAME, data)
        .into_iter();
    Project {
        id: abi_next_panic!(vals),
        owner: abi_next_panic!(vals),
        name: abi_next_panic!(vals),
        description: abi_next_panic!(vals),
        url: abi_next_panic!(vals),
        znn_funds_needed: abi_next_panic!(vals),
        qsr_funds_needed: abi_next_panic!(vals),
        creation_timestamp: abi_next_panic!(vals),
        last_update_timestamp: abi_next_panic!(vals),
        status: abi_next_panic!(vals),
        phase_ids: abi_next_panic!(vals),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phase {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "projectID")]
    pub project_id: Hash,
    #[serde(rename = "name")]
    pub name: GoString,
    #[serde(rename = "description")]
    pub description: GoString,
    #[serde(rename = "url")]
    pub url: GoString,
    #[serde(rename = "znnFundsNeeded", with = "bigint_string")]
    pub znn_funds_needed: I512,
    #[serde(rename = "qsrFundsNeeded", with = "bigint_string")]
    pub qsr_funds_needed: I512,
    #[serde(rename = "creationTimestamp")]
    pub creation_timestamp: i64,
    #[serde(rename = "acceptedTimestamp")]
    pub accepted_timestamp: i64,
    #[serde(rename = "status")]
    pub status: u8,
}

impl Phase {
    pub fn key(&self) -> Vec<u8> {
        key_with_prefix(PHASE_KEY_PREFIX, &[self.id.bytes()])
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_ACCELERATOR.pack_variable_panic(
            PHASE_VARIABLE_NAME,
            abi_vals![
                self.id,
                self.project_id,
                self.name,
                self.description,
                self.url,
                self.znn_funds_needed,
                self.qsr_funds_needed,
                self.creation_timestamp,
                self.accepted_timestamp,
                self.status
            ],
        )
    }

    pub fn save(&self, db: &mut dyn KvWrite) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }

    pub fn delete(&self, db: &mut dyn KvWrite) {
        deal_with_err(db.delete(&self.key()));
    }
}

fn parse_phase(data: &[u8]) -> Phase {
    let mut vals = ABI_ACCELERATOR
        .unpack_variable_panic(PHASE_VARIABLE_NAME, data)
        .into_iter();
    Phase {
        id: abi_next_panic!(vals),
        project_id: abi_next_panic!(vals),
        name: abi_next_panic!(vals),
        description: abi_next_panic!(vals),
        url: abi_next_panic!(vals),
        znn_funds_needed: abi_next_panic!(vals),
        qsr_funds_needed: abi_next_panic!(vals),
        creation_timestamp: abi_next_panic!(vals),
        accepted_timestamp: abi_next_panic!(vals),
        status: abi_next_panic!(vals),
    }
}

pub fn get_project_list(db: &dyn KvRead) -> Result<Vec<Project>, DefinitionError> {
    let mut list = Vec::new();
    scan_prefix_panic(db, &[PROJECT_KEY_PREFIX], |_, data| {
        if !data.is_empty() {
            list.push(parse_project(data));
        }
    });
    Ok(list)
}

pub fn get_project_entry(db: &dyn KvRead, id: Hash) -> Result<Project, DefinitionError> {
    let data = deal_with_err(db.get(&key_with_prefix(PROJECT_KEY_PREFIX, &[id.bytes()])))
        .unwrap_or_default();
    if data.is_empty() {
        Err(VmError::DataNonExistent.into())
    } else {
        Ok(parse_project(&data))
    }
}

pub fn get_phase_entry(db: &dyn KvRead, id: Hash) -> Result<Phase, DefinitionError> {
    let data = deal_with_err(db.get(&key_with_prefix(PHASE_KEY_PREFIX, &[id.bytes()])))
        .unwrap_or_default();
    if data.is_empty() {
        Err(VmError::DataNonExistent.into())
    } else {
        Ok(parse_phase(&data))
    }
}
