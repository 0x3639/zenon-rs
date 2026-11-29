//! Plasma embedded-contract ABI, storage types, and Dynamic Plasma variable defaults.
//!
//! 1:1 port of Go `vm/embedded/definition/plasma.go`.

use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::db::Db;
use zenon_common::params::{
    ProtocolParams, DEFAULT_FUSED_PLASMA_TARGET, DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM,
    DEFAULT_MAX_PRICE_CHANGE_PERCENT, DEFAULT_POW_PLASMA_TARGET, DEFAULT_PRICE_CHANGE_DENOMINATOR,
};
use zenon_common::types::{Address, Hash, ADDRESS_SIZE};

use crate::abi::{AbiContract, AbiValue};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::serde_helpers::bigint_number;

pub const JSON_PLASMA: &str = r#"
	[
		{"type":"function","name":"Fuse", "inputs":[
			{"name":"address","type":"address"}
		]},
		{"type":"function","name":"CancelFuse","inputs":[
			{"name":"id","type":"hash"}
		]},
		{"type":"function","name":"SetVariables", "inputs":[
			{"name":"maxBasePlasmaInMomentum","type":"uint64"},
			{"name":"fusedPlasmaTarget","type":"uint64"},
			{"name":"powPlasmaTarget","type":"uint64"},
			{"name":"maxPriceChangePercent","type":"uint8"},
			{"name":"priceChangeDenominator","type":"uint8"}
		]},

		{"type":"variable","name":"fusionInfo","inputs":[
			{"name":"amount","type":"uint256"},
			{"name":"expirationHeight","type":"uint64"},
			{"name":"beneficiary","type":"address"}
		]},
		{"type":"variable","name":"fusedAmount","inputs":[
			{"name":"amount","type":"uint256"}
		]},
		{"type":"variable","name":"plasmaVariables","inputs":[
			{"name":"maxBasePlasmaInMomentum","type":"uint64"},
			{"name":"fusedPlasmaTarget","type":"uint64"},
			{"name":"powPlasmaTarget","type":"uint64"},
			{"name":"maxPriceChangePercent","type":"uint8"},
			{"name":"priceChangeDenominator","type":"uint8"}
		]}
	]"#;

pub const FUSE_METHOD_NAME: &str = "Fuse";
pub const CANCEL_FUSE_METHOD_NAME: &str = "CancelFuse";

pub const MAX_BASE_PLASMA_IN_MOMENTUM_UPPER_LIMIT: u64 = 2_100_000_000;
pub const MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT: u64 = 210_000;
pub const FUSED_PLASMA_TARGET_LOWER_LIMIT: u64 = 1;
pub const POW_PLASMA_TARGET_LOWER_LIMIT: u64 = 1;
pub const MAX_PRICE_CHANGE_PERCENT_UPPER_LIMIT: u8 = 100;
pub const MAX_PRICE_CHANGE_PERCENT_LOWER_LIMIT: u8 = 1;
pub const PRICE_CHANGE_DENOMINATOR_UPPER_LIMIT: u8 = 100;
pub const PRICE_CHANGE_DENOMINATOR_LOWER_LIMIT: u8 = 1;

pub const VARIABLE_NAME_FUSION_INFO: &str = "fusionInfo";
pub const VARIABLE_NAME_FUSED_AMOUNT: &str = "fusedAmount";
pub const VARIABLE_NAME_PLASMA_VARIABLES: &str = "plasmaVariables";

pub const DEFAULT_MAX_BASE_PLASMA: u64 = DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM;
pub const DEFAULT_FUSED_TARGET: u64 = DEFAULT_FUSED_PLASMA_TARGET;
pub const DEFAULT_POW_TARGET: u64 = DEFAULT_POW_PLASMA_TARGET;
pub const DEFAULT_MAX_PRICE_CHANGE_PCT: u8 = DEFAULT_MAX_PRICE_CHANGE_PERCENT;
pub const DEFAULT_PRICE_CHANGE_DENOM: u8 = DEFAULT_PRICE_CHANGE_DENOMINATOR;

/// Parsed ABI of the plasma embedded contract (`definition.ABIPlasma`).
pub static ABI_PLASMA: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_PLASMA));

pub const FUSION_INFO_KEY_PREFIX: [u8; 1] = [1];
pub const FUSED_AMOUNT_KEY_PREFIX: [u8; 1] = [2];
pub const VARIABLES_KEY_PREFIX: [u8; 1] = [3];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FusionInfo {
    #[serde(rename = "owner")]
    pub owner: Address,
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "amount", with = "bigint_number")]
    pub amount: BigInt,
    #[serde(rename = "withdrawHeight")]
    pub expiration_height: u64,
    #[serde(rename = "beneficiaryAddress")]
    pub beneficiary: Address,
}

impl FusionInfo {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PLASMA.pack_variable(
            VARIABLE_NAME_FUSION_INFO,
            &[
                AbiValue::from(&self.amount),
                self.expiration_height.into(),
                self.beneficiary.into(),
            ],
        )?;
        db.put(&get_fusion_info_key(self.owner, self.id), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_fusion_info_key(self.owner, self.id))?;
        Ok(())
    }
}

pub fn get_fusion_info_key(addr: Address, hash: Hash) -> Vec<u8> {
    join_bytes(&[&FUSION_INFO_KEY_PREFIX, addr.bytes(), hash.bytes()])
}

fn is_fusion_info_key(key: &[u8]) -> bool {
    key.len() > 1 + ADDRESS_SIZE && key[0] == FUSION_INFO_KEY_PREFIX[0]
}

fn unmarshal_fusion_info_key(key: &[u8]) -> Result<(Hash, Address), DefinitionError> {
    if !is_fusion_info_key(key) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not fusion info key".to_owned(),
        ));
    }
    let id = Hash::from_bytes(&key[1 + ADDRESS_SIZE..])?;
    let owner = Address::from_bytes(&key[1..1 + ADDRESS_SIZE])?;
    Ok((id, owner))
}

fn parse_fusion_info(key: &[u8], data: &[u8]) -> Result<FusionInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PLASMA
        .unpack_variable(VARIABLE_NAME_FUSION_INFO, data)?
        .into_iter();
    let amount = vals.next().unwrap().into_big_int()?;
    let expiration_height = vals.next().unwrap().into_u64()?;
    let beneficiary = vals.next().unwrap().into_address()?;
    let (id, owner) = unmarshal_fusion_info_key(key)?;
    Ok(FusionInfo {
        owner,
        id,
        amount,
        expiration_height,
        beneficiary,
    })
}

pub fn get_fusion_info(
    db: &dyn Db,
    owner: Address,
    id: Hash,
) -> Result<FusionInfo, DefinitionError> {
    let key = get_fusion_info_key(owner, id);
    let data = db.get(&key)?;
    parse_fusion_info(&key, &data)
}

pub fn get_fusion_info_list_by_owner(
    db: &dyn Db,
    owner: Address,
) -> Result<(Vec<FusionInfo>, BigInt), DefinitionError> {
    let mut fused_amount = BigInt::ZERO;
    let prefix = join_bytes(&[&FUSION_INFO_KEY_PREFIX, owner.bytes()]);
    let mut iterator = db.new_iterator(&prefix);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                let msg = err.to_string();
                iterator.release();
                return Err(DefinitionError::Db(zenon_common::db::DbError::Other(msg)));
            }
            break;
        }
        let key = iterator.key().unwrap_or(&[]);
        let val = iterator.value().unwrap_or(&[]);
        match parse_fusion_info(key, val) {
            Ok(info) => {
                fused_amount += &info.amount;
                list.push(info);
            }
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => continue,
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok((list, fused_amount))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FusedAmount {
    pub beneficiary: Address,
    #[serde(with = "bigint_number")]
    pub amount: BigInt,
}

impl FusedAmount {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PLASMA
            .pack_variable(VARIABLE_NAME_FUSED_AMOUNT, &[AbiValue::from(&self.amount)])?;
        db.put(&get_fused_amount_key(self.beneficiary), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_fused_amount_key(self.beneficiary))?;
        Ok(())
    }
}

pub fn get_fused_amount_key(beneficiary: Address) -> Vec<u8> {
    join_bytes(&[&FUSED_AMOUNT_KEY_PREFIX, beneficiary.bytes()])
}

fn is_fused_amount_key(key: &[u8]) -> bool {
    key.first() == Some(&FUSED_AMOUNT_KEY_PREFIX[0])
}

fn unmarshal_fused_amount_key(key: &[u8]) -> Result<Address, DefinitionError> {
    if !is_fused_amount_key(key) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not fused amount key".to_owned(),
        ));
    }
    Ok(Address::from_bytes(&key[1..])?)
}

fn parse_fused_amount(key: &[u8], data: &[u8]) -> Result<FusedAmount, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PLASMA
        .unpack_variable(VARIABLE_NAME_FUSED_AMOUNT, data)?
        .into_iter();
    let amount = vals.next().unwrap().into_big_int()?;
    let beneficiary = unmarshal_fused_amount_key(key)?;
    Ok(FusedAmount {
        beneficiary,
        amount,
    })
}

pub fn get_fused_amount(db: &dyn Db, beneficiary: Address) -> Result<FusedAmount, DefinitionError> {
    let key = get_fused_amount_key(beneficiary);
    let data = db.get(&key)?;
    match parse_fused_amount(&key, &data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(FusedAmount {
            beneficiary,
            amount: BigInt::ZERO,
        }),
        other => other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PlasmaVariables {
    pub max_base_plasma_in_momentum: u64,
    pub fused_plasma_target: u64,
    pub pow_plasma_target: u64,
    pub max_price_change_percent: u8,
    pub price_change_denominator: u8,
}

impl PlasmaVariables {
    pub fn defaults() -> Self {
        Self {
            max_base_plasma_in_momentum: DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM,
            fused_plasma_target: DEFAULT_FUSED_PLASMA_TARGET,
            pow_plasma_target: DEFAULT_POW_PLASMA_TARGET,
            max_price_change_percent: DEFAULT_MAX_PRICE_CHANGE_PERCENT,
            price_change_denominator: DEFAULT_PRICE_CHANGE_DENOMINATOR,
        }
    }

    pub fn defaults_from_params(params: &ProtocolParams) -> Self {
        Self {
            max_base_plasma_in_momentum: params.default_max_base_plasma_in_momentum,
            fused_plasma_target: params.default_fused_plasma_target,
            pow_plasma_target: params.default_pow_plasma_target,
            max_price_change_percent: params.default_max_price_change_percent,
            price_change_denominator: params.default_price_change_denominator,
        }
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PLASMA.pack_variable(
            VARIABLE_NAME_PLASMA_VARIABLES,
            &[
                self.max_base_plasma_in_momentum.into(),
                self.fused_plasma_target.into(),
                self.pow_plasma_target.into(),
                self.max_price_change_percent.into(),
                self.price_change_denominator.into(),
            ],
        )?;
        db.put(&VARIABLES_KEY_PREFIX, &data)?;
        Ok(())
    }
}

impl Default for PlasmaVariables {
    fn default() -> Self {
        Self::defaults()
    }
}

fn parse_plasma_variables(data: &[u8]) -> Result<PlasmaVariables, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PLASMA
        .unpack_variable(VARIABLE_NAME_PLASMA_VARIABLES, data)?
        .into_iter();
    let max_base_plasma_in_momentum = vals.next().unwrap().into_u64()?;
    let fused_plasma_target = vals.next().unwrap().into_u64()?;
    let pow_plasma_target = vals.next().unwrap().into_u64()?;
    let max_price_change_percent = vals.next().unwrap().into_u8()?;
    let price_change_denominator = vals.next().unwrap().into_u8()?;
    Ok(PlasmaVariables {
        max_base_plasma_in_momentum,
        fused_plasma_target,
        pow_plasma_target,
        max_price_change_percent,
        price_change_denominator,
    })
}

pub fn get_plasma_variables(db: &dyn Db) -> Result<PlasmaVariables, DefinitionError> {
    let data = db.get(&VARIABLES_KEY_PREFIX)?;
    match parse_plasma_variables(&data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(PlasmaVariables::defaults()),
        other => other,
    }
}

pub fn get_plasma_variables_with_params(
    db: &dyn Db,
    params: &ProtocolParams,
) -> Result<PlasmaVariables, DefinitionError> {
    let data = db.get(&VARIABLES_KEY_PREFIX)?;
    match parse_plasma_variables(&data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => {
            Ok(PlasmaVariables::defaults_from_params(params))
        }
        other => other,
    }
}
