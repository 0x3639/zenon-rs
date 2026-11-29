//! Accelerator-Z embedded-contract ABI, project/phase storage types, and historical prefixes (12, 13).
//!
//! 1:1 port of Go `vm/embedded/definition/accelerator.go`.

use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::db::Db;
use zenon_common::errors::deal_with_err;
use zenon_common::types::{Address, Hash};

use crate::abi::{AbiContract, AbiValue, GoString};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::serde_helpers::{bigint_number, bigint_string};

pub const VOTING_STATUS: u8 = 0;
pub const ACTIVE_STATUS: u8 = 1;
pub const PAID_STATUS: u8 = 2;
pub const CLOSED_STATUS: u8 = 3;
pub const COMPLETED_STATUS: u8 = 4;

pub const JSON_ACCELERATOR: &str = r#"
	[
		{"type":"function","name":"Update", "inputs":[]},
		{"type":"function","name":"Donate", "inputs":[]},
		
		{"type":"function","name":"CreateProject", "inputs":[
			{"name":"name","type":"string"},
			{"name":"description","type":"string"},
			{"name":"url","type":"string"},
			{"name":"znnFundsNeeded","type":"uint256"},
			{"name":"qsrFundsNeeded","type":"uint256"}
		]},
		{"type":"function","name":"AddPhase", "inputs":[
			{"name":"id","type":"hash"},
			{"name":"name","type":"string"},
			{"name":"description","type":"string"},
			{"name":"url","type":"string"},
			{"name":"znnFundsNeeded","type":"uint256"},
			{"name":"qsrFundsNeeded","type":"uint256"}
		]},
		{"type":"function","name":"UpdatePhase", "inputs":[
			{"name":"id","type":"hash"},
			{"name":"name","type":"string"},
			{"name":"description","type":"string"},
			{"name":"url","type":"string"},
			{"name":"znnFundsNeeded","type":"uint256"},
			{"name":"qsrFundsNeeded","type":"uint256"}
		]},
		{"type":"function","name":"VoteByName","inputs":[
			{"name":"id","type":"hash"},
			{"name":"name","type":"string"},
			{"name":"vote","type":"uint8"}
		]},
		{"type":"function","name":"VoteByProdAddress","inputs":[
			{"name":"id","type":"hash"},
			{"name":"vote","type":"uint8"}
		]},

		{"type":"variable","name":"project","inputs":[
			{"name":"id", "type":"hash"},
			{"name":"owner","type":"address"},
			{"name":"name","type":"string"},
			{"name":"description","type":"string"},
			{"name":"url","type":"string"},
			{"name":"znnFundsNeeded","type":"uint256"},
			{"name":"qsrFundsNeeded","type":"uint256"},
			{"name":"creationTimestamp","type":"int64"},
			{"name":"lastUpdateTimestamp","type":"int64"},
			{"name":"status","type":"uint8"},
			{"name":"phaseIds","type":"hash[]"}
		]},

		{"type":"variable","name":"phase","inputs":[
			{"name":"id", "type":"hash"},
			{"name":"projectId", "type":"hash"},
			{"name":"name","type":"string"},
			{"name":"description","type":"string"},
			{"name":"url","type":"string"},
			{"name":"znnFundsNeeded","type":"uint256"},
			{"name":"qsrFundsNeeded","type":"uint256"},
			{"name":"creationTimestamp","type":"int64"},
			{"name":"acceptedTimestamp","type":"int64"},
			{"name":"status","type":"uint8"}
		]}
	]"#;

pub const CREATE_PROJECT_METHOD_NAME: &str = "CreateProject";
pub const ADD_PHASE_METHOD_NAME: &str = "AddPhase";
pub const UPDATE_PHASE_METHOD_NAME: &str = "UpdatePhase";
pub const PROJECT_VARIABLE_NAME: &str = "project";
pub const PHASE_VARIABLE_NAME: &str = "phase";

/// Historical on-chain storage key prefixes (`12` and `13`; must never change).
pub const PROJECT_KEY_PREFIX: u8 = 12;
pub const PHASE_KEY_PREFIX: u8 = 13;

/// Parsed ABI of the accelerator embedded contract (`definition.ABIAccelerator`).
pub static ABI_ACCELERATOR: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_ACCELERATOR));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceleratorParam {
    pub id: Hash,
    pub name: GoString,
    pub description: GoString,
    pub url: GoString,
    pub znn_funds_needed: BigInt,
    pub qsr_funds_needed: BigInt,
}

impl AcceleratorParam {
    pub fn unpack_create_project(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_ACCELERATOR
            .unpack_method(CREATE_PROJECT_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: Hash::ZERO,
            name: vals.next().unwrap().into_go_string()?,
            description: vals.next().unwrap().into_go_string()?,
            url: vals.next().unwrap().into_go_string()?,
            znn_funds_needed: vals.next().unwrap().into_big_int()?,
            qsr_funds_needed: vals.next().unwrap().into_big_int()?,
        })
    }

    pub fn pack_create_project(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_ACCELERATOR.pack_method(
            CREATE_PROJECT_METHOD_NAME,
            &[
                AbiValue::from(&self.name),
                AbiValue::from(&self.description),
                AbiValue::from(&self.url),
                AbiValue::from(&self.znn_funds_needed),
                AbiValue::from(&self.qsr_funds_needed),
            ],
        )?)
    }

    pub fn unpack_phase_method(method: &str, input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_ACCELERATOR.unpack_method(method, input)?.into_iter();
        Ok(Self {
            id: vals.next().unwrap().into_hash()?,
            name: vals.next().unwrap().into_go_string()?,
            description: vals.next().unwrap().into_go_string()?,
            url: vals.next().unwrap().into_go_string()?,
            znn_funds_needed: vals.next().unwrap().into_big_int()?,
            qsr_funds_needed: vals.next().unwrap().into_big_int()?,
        })
    }

    pub fn pack_phase_method(&self, method: &str) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_ACCELERATOR.pack_method(
            method,
            &[
                self.id.into(),
                AbiValue::from(&self.name),
                AbiValue::from(&self.description),
                AbiValue::from(&self.url),
                AbiValue::from(&self.znn_funds_needed),
                AbiValue::from(&self.qsr_funds_needed),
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
    pub znn_funds_needed: BigInt,
    #[serde(rename = "qsrFundsNeeded", with = "bigint_number")]
    pub qsr_funds_needed: BigInt,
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
        join_bytes(&[&[PROJECT_KEY_PREFIX], self.id.bytes()])
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_ACCELERATOR.pack_variable_panic(
            PROJECT_VARIABLE_NAME,
            &[
                self.id.into(),
                self.owner.into(),
                AbiValue::from(&self.name),
                AbiValue::from(&self.description),
                AbiValue::from(&self.url),
                AbiValue::from(&self.znn_funds_needed),
                AbiValue::from(&self.qsr_funds_needed),
                self.creation_timestamp.into(),
                self.last_update_timestamp.into(),
                self.status.into(),
                self.phase_ids.as_slice().into(),
            ],
        )
    }

    pub fn save(&self, db: &dyn Db) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }

    pub fn delete(&self, db: &dyn Db) {
        deal_with_err(db.delete(&self.key()));
    }

    pub fn get_current_phase(&self, db: &dyn Db) -> Result<Phase, DefinitionError> {
        if let Some(&last_id) = self.phase_ids.last() {
            get_phase_entry(db, last_id)
        } else {
            Err(VmError::DataNonExistent.into())
        }
    }
}

fn parse_project(data: &[u8]) -> Project {
    let mut vals = ABI_ACCELERATOR
        .unpack_variable_panic(PROJECT_VARIABLE_NAME, data)
        .into_iter();
    Project {
        id: deal_with_err(vals.next().unwrap().into_hash()),
        owner: deal_with_err(vals.next().unwrap().into_address()),
        name: deal_with_err(vals.next().unwrap().into_go_string()),
        description: deal_with_err(vals.next().unwrap().into_go_string()),
        url: deal_with_err(vals.next().unwrap().into_go_string()),
        znn_funds_needed: deal_with_err(vals.next().unwrap().into_big_int()),
        qsr_funds_needed: deal_with_err(vals.next().unwrap().into_big_int()),
        creation_timestamp: deal_with_err(vals.next().unwrap().into_i64()),
        last_update_timestamp: deal_with_err(vals.next().unwrap().into_i64()),
        status: deal_with_err(vals.next().unwrap().into_u8()),
        phase_ids: deal_with_err(vals.next().unwrap().into_vec_hash()),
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
    pub znn_funds_needed: BigInt,
    #[serde(rename = "qsrFundsNeeded", with = "bigint_string")]
    pub qsr_funds_needed: BigInt,
    #[serde(rename = "creationTimestamp")]
    pub creation_timestamp: i64,
    #[serde(rename = "acceptedTimestamp")]
    pub accepted_timestamp: i64,
    #[serde(rename = "status")]
    pub status: u8,
}

impl Phase {
    pub fn key(&self) -> Vec<u8> {
        join_bytes(&[&[PHASE_KEY_PREFIX], self.id.bytes()])
    }

    pub fn data(&self) -> Vec<u8> {
        ABI_ACCELERATOR.pack_variable_panic(
            PHASE_VARIABLE_NAME,
            &[
                self.id.into(),
                self.project_id.into(),
                AbiValue::from(&self.name),
                AbiValue::from(&self.description),
                AbiValue::from(&self.url),
                AbiValue::from(&self.znn_funds_needed),
                AbiValue::from(&self.qsr_funds_needed),
                self.creation_timestamp.into(),
                self.accepted_timestamp.into(),
                self.status.into(),
            ],
        )
    }

    pub fn save(&self, db: &dyn Db) {
        deal_with_err(db.put(&self.key(), &self.data()));
    }

    pub fn delete(&self, db: &dyn Db) {
        deal_with_err(db.delete(&self.key()));
    }
}

fn parse_phase(data: &[u8]) -> Phase {
    let mut vals = ABI_ACCELERATOR
        .unpack_variable_panic(PHASE_VARIABLE_NAME, data)
        .into_iter();
    Phase {
        id: deal_with_err(vals.next().unwrap().into_hash()),
        project_id: deal_with_err(vals.next().unwrap().into_hash()),
        name: deal_with_err(vals.next().unwrap().into_go_string()),
        description: deal_with_err(vals.next().unwrap().into_go_string()),
        url: deal_with_err(vals.next().unwrap().into_go_string()),
        znn_funds_needed: deal_with_err(vals.next().unwrap().into_big_int()),
        qsr_funds_needed: deal_with_err(vals.next().unwrap().into_big_int()),
        creation_timestamp: deal_with_err(vals.next().unwrap().into_i64()),
        accepted_timestamp: deal_with_err(vals.next().unwrap().into_i64()),
        status: deal_with_err(vals.next().unwrap().into_u8()),
    }
}

/// Returns every stored project in storage-key order, skipping empty-value entries/tombstones.
pub fn get_project_list(db: &dyn Db) -> Result<Vec<Project>, DefinitionError> {
    let mut iterator = db.new_iterator(&[PROJECT_KEY_PREFIX]);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                deal_with_err(Err::<(), _>(err));
            }
            break;
        }
        if let Some(data) = iterator.value() {
            if !data.is_empty() {
                list.push(parse_project(data));
            }
        }
    }
    iterator.release();
    Ok(list)
}

pub fn get_project_entry(db: &dyn Db, id: Hash) -> Result<Project, DefinitionError> {
    let key = join_bytes(&[&[PROJECT_KEY_PREFIX], id.bytes()]);
    let data = deal_with_err(db.get(&key));
    if data.is_empty() {
        Err(VmError::DataNonExistent.into())
    } else {
        Ok(parse_project(&data))
    }
}

pub fn get_phase_entry(db: &dyn Db, id: Hash) -> Result<Phase, DefinitionError> {
    let key = join_bytes(&[&[PHASE_KEY_PREFIX], id.bytes()]);
    let data = deal_with_err(db.get(&key));
    if data.is_empty() {
        Err(VmError::DataNonExistent.into())
    } else {
        Ok(parse_phase(&data))
    }
}
