//! Plasma embedded-contract ABI, storage types, and Dynamic Plasma variable defaults.
//!
//! 1:1 port of Go `vm/embedded/definition/plasma.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::math::I512;
use zenon_common::params::{
    ProtocolParams, DEFAULT_FUSED_PLASMA_TARGET, DEFAULT_MAX_BASE_PLASMA_IN_MOMENTUM,
    DEFAULT_MAX_PRICE_CHANGE_PERCENT, DEFAULT_POW_PLASMA_TARGET, DEFAULT_PRICE_CHANGE_DENOMINATOR,
};
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, Hash};

use crate::abi::AbiContract;

use super::error::DefinitionError;
use super::macros::{
    decode_var_values, get_or_empty, iterate_skip_nonexistent, key_with_prefix,
    or_default_if_nonexistent, unmarshal_prefixed_addr, unmarshal_prefixed_addr_hash,
};
use super::serde_helpers::bigint_number;

pub const JSON_PLASMA: &str = r#"[
	{"type":"function","name":"Fuse","inputs":[{"name":"address","type":"address"}]},
	{"type":"function","name":"CancelFuse","inputs":[{"name":"id","type":"hash"}]},
	{"type":"function","name":"SetVariables","inputs":[{"name":"maxBasePlasmaInMomentum","type":"uint64"},{"name":"fusedPlasmaTarget","type":"uint64"},{"name":"powPlasmaTarget","type":"uint64"},{"name":"maxPriceChangePercent","type":"uint8"},{"name":"priceChangeDenominator","type":"uint8"}]},
	{"type":"variable","name":"fusionInfo","inputs":[{"name":"amount","type":"uint256"},{"name":"expirationHeight","type":"uint64"},{"name":"beneficiary","type":"address"}]},
	{"type":"variable","name":"fusedAmount","inputs":[{"name":"amount","type":"uint256"}]},
	{"type":"variable","name":"plasmaVariables","inputs":[{"name":"maxBasePlasmaInMomentum","type":"uint64"},{"name":"fusedPlasmaTarget","type":"uint64"},{"name":"powPlasmaTarget","type":"uint64"},{"name":"maxPriceChangePercent","type":"uint8"},{"name":"priceChangeDenominator","type":"uint8"}]}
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

pub static ABI_PLASMA: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_PLASMA).expect("valid static embedded ABI JSON"));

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
    pub amount: I512,
    #[serde(rename = "withdrawHeight")]
    pub expiration_height: u64,
    #[serde(rename = "beneficiaryAddress")]
    pub beneficiary: Address,
}

impl FusionInfo {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PLASMA.pack_variable(
            VARIABLE_NAME_FUSION_INFO,
            abi_vals![self.amount, self.expiration_height, self.beneficiary],
        )?;
        db.put(&get_fusion_info_key(self.owner, self.id), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_fusion_info_key(self.owner, self.id))?;
        Ok(())
    }
}

pub fn get_fusion_info_key(addr: Address, hash: Hash) -> Vec<u8> {
    key_with_prefix(FUSION_INFO_KEY_PREFIX[0], &[addr.bytes(), hash.bytes()])
}

pub(super) fn parse_fusion_info(key: &[u8], data: &[u8]) -> Result<FusionInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_PLASMA, VARIABLE_NAME_FUSION_INFO, data)?;
    let amount = abi_next!(vals);
    let expiration_height = abi_next!(vals);
    let beneficiary = abi_next!(vals);
    let (id, owner) = unmarshal_prefixed_addr_hash(
        key,
        FUSION_INFO_KEY_PREFIX[0],
        "invalid key! Not fusion info key",
    )?;
    Ok(FusionInfo {
        owner,
        id,
        amount,
        expiration_height,
        beneficiary,
    })
}

pub fn get_fusion_info(
    db: &dyn KvRead,
    owner: Address,
    id: Hash,
) -> Result<FusionInfo, DefinitionError> {
    let key = get_fusion_info_key(owner, id);
    parse_fusion_info(&key, &get_or_empty(db, &key)?)
}

pub fn get_fusion_info_list_by_owner(
    db: &dyn KvRead,
    owner: Address,
) -> Result<(Vec<FusionInfo>, I512), DefinitionError> {
    let mut fused_amount = I512::ZERO;
    let mut list = Vec::new();
    let prefix = key_with_prefix(FUSION_INFO_KEY_PREFIX[0], &[owner.bytes()]);
    iterate_skip_nonexistent(db, &prefix, parse_fusion_info, |info| {
        fused_amount = fused_amount
            .checked_add(info.amount)
            .ok_or_else(|| DefinitionError::Other("fused amount overflow".to_owned()))?;
        list.push(info);
        Ok(())
    })?;
    Ok((list, fused_amount))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FusedAmount {
    pub beneficiary: Address,
    #[serde(with = "bigint_number")]
    pub amount: I512,
}

impl FusedAmount {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PLASMA.pack_variable(VARIABLE_NAME_FUSED_AMOUNT, abi_vals![self.amount])?;
        db.put(&get_fused_amount_key(self.beneficiary), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_fused_amount_key(self.beneficiary))?;
        Ok(())
    }
}

pub fn get_fused_amount_key(beneficiary: Address) -> Vec<u8> {
    key_with_prefix(FUSED_AMOUNT_KEY_PREFIX[0], &[beneficiary.bytes()])
}

fn parse_fused_amount(key: &[u8], data: &[u8]) -> Result<FusedAmount, DefinitionError> {
    let mut vals = decode_var_values(&ABI_PLASMA, VARIABLE_NAME_FUSED_AMOUNT, data)?;
    let amount = abi_next!(vals);
    let beneficiary = unmarshal_prefixed_addr(
        key,
        FUSED_AMOUNT_KEY_PREFIX[0],
        "invalid key! Not fused amount key",
    )?;
    Ok(FusedAmount {
        beneficiary,
        amount,
    })
}

pub fn get_fused_amount(
    db: &dyn KvRead,
    beneficiary: Address,
) -> Result<FusedAmount, DefinitionError> {
    let key = get_fused_amount_key(beneficiary);
    let data = get_or_empty(db, &key)?;
    or_default_if_nonexistent(parse_fused_amount(&key, &data), || FusedAmount {
        beneficiary,
        amount: I512::ZERO,
    })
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

    /// Whether every variable is inside the limits `SetVariables` and the genesis config accept.
    #[must_use]
    pub fn within_limits(&self) -> bool {
        (MAX_BASE_PLASMA_IN_MOMENTUM_LOWER_LIMIT..=MAX_BASE_PLASMA_IN_MOMENTUM_UPPER_LIMIT)
            .contains(&self.max_base_plasma_in_momentum)
            && self
                .max_base_plasma_in_momentum
                .checked_sub(self.fused_plasma_target)
                .is_some_and(|rest| self.pow_plasma_target <= rest)
            && self.fused_plasma_target >= FUSED_PLASMA_TARGET_LOWER_LIMIT
            && self.pow_plasma_target >= POW_PLASMA_TARGET_LOWER_LIMIT
            && (MAX_PRICE_CHANGE_PERCENT_LOWER_LIMIT..=MAX_PRICE_CHANGE_PERCENT_UPPER_LIMIT)
                .contains(&self.max_price_change_percent)
            && (PRICE_CHANGE_DENOMINATOR_LOWER_LIMIT..=PRICE_CHANGE_DENOMINATOR_UPPER_LIMIT)
                .contains(&self.price_change_denominator)
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PLASMA.pack_variable(
            VARIABLE_NAME_PLASMA_VARIABLES,
            abi_vals![
                self.max_base_plasma_in_momentum,
                self.fused_plasma_target,
                self.pow_plasma_target,
                self.max_price_change_percent,
                self.price_change_denominator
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
    let mut vals = decode_var_values(&ABI_PLASMA, VARIABLE_NAME_PLASMA_VARIABLES, data)?;
    Ok(PlasmaVariables {
        max_base_plasma_in_momentum: abi_next!(vals),
        fused_plasma_target: abi_next!(vals),
        pow_plasma_target: abi_next!(vals),
        max_price_change_percent: abi_next!(vals),
        price_change_denominator: abi_next!(vals),
    })
}

pub fn get_plasma_variables(db: &dyn KvRead) -> Result<PlasmaVariables, DefinitionError> {
    or_default_if_nonexistent(
        parse_plasma_variables(&get_or_empty(db, &VARIABLES_KEY_PREFIX)?),
        PlasmaVariables::defaults,
    )
}

pub fn get_plasma_variables_with_params(
    db: &dyn KvRead,
    params: &ProtocolParams,
) -> Result<PlasmaVariables, DefinitionError> {
    or_default_if_nonexistent(
        parse_plasma_variables(&get_or_empty(db, &VARIABLES_KEY_PREFIX)?),
        || PlasmaVariables::defaults_from_params(params),
    )
}
