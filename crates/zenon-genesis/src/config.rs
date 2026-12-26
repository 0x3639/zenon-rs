//! Genesis configuration schema and file loader (go-zenon-v1 `internal/genesis/config.go`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use zenon_abi::abi::GoString;
use zenon_abi::definition::{
    DelegationInfo, FusionInfo, LegacyPillarEntry, PillarInfo, PlasmaVariables, Spork, SwapAssets,
    TokenInfo,
};
use zenon_chain::store::Genesis;
use zenon_common::go_fmt::go_path_error;
use zenon_common::math::{I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, ZenonTokenStandard};

use crate::check::check_genesis;
use crate::embedded_genesis::embedded_genesis;
use crate::errors::{GenesisError, GenesisErrorKind};
use crate::genesis::new_genesis_with_params;

/// Builds the genesis from the Alphanet config embedded in the binary (see
/// `embedded_genesis.json`). The embedded config is trusted and not re-validated at startup.
#[must_use]
pub fn make_embedded_genesis_config() -> Arc<dyn Genesis> {
    make_embedded_genesis_config_with_params(Arc::new(ProtocolParams::default()))
}

/// Parameterized variant of [`make_embedded_genesis_config`] threading explicit [`ProtocolParams`].
#[must_use]
pub fn make_embedded_genesis_config_with_params(params: Arc<ProtocolParams>) -> Arc<dyn Genesis> {
    new_genesis_with_params(embedded_genesis(), params)
}

/// Parses one genesis document exactly like go-zenon-v1 (`genesis.ParseGenesisJSON`): same
/// accepted shapes, same limits, same error texts. The result is not validated yet, see
/// [`check_genesis`].
pub fn decode_genesis_config_json(bytes: &[u8]) -> Result<GenesisConfig, GenesisError> {
    crate::json_decode::parse_genesis_json(bytes)
}

/// Reads and parses the genesis file at `path` (`genesis.LoadGenesisFile`). Like
/// [`decode_genesis_config_json`] it does not validate the config.
pub fn load_genesis_file(path: impl AsRef<Path>) -> Result<GenesisConfig, GenesisError> {
    let path = path.as_ref();
    let bytes = read_file(path)
        .map_err(|message| GenesisError::from_message(GenesisErrorKind::ReadFile, message))?;
    decode_genesis_config_json(&bytes)
}

/// Go `os.ReadFile`, whose error names the step that failed: a directory opens but does not read.
fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|err| go_path_error("open", path, &err))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| go_path_error("read", path, &err))?;
    Ok(bytes)
}

/// Loads the genesis file at `genesis_file`, validates it with [`check_genesis`] and builds the
/// genesis state from it.
pub fn read_genesis_config_from_file(
    genesis_file: impl AsRef<Path>,
) -> Result<Arc<dyn Genesis>, GenesisError> {
    read_genesis_config_from_file_with_params(genesis_file, Arc::new(ProtocolParams::default()))
}

/// Parameterized variant of [`read_genesis_config_from_file`] threading explicit [`ProtocolParams`].
pub fn read_genesis_config_from_file_with_params(
    genesis_file: impl AsRef<Path>,
    params: Arc<ProtocolParams>,
) -> Result<Arc<dyn Genesis>, GenesisError> {
    let config = load_genesis_file(genesis_file)?;
    check_genesis(Some(&config))?;
    Ok(new_genesis_with_params(&config, params))
}

/// Widens a genesis amount to the signed type of the contract definitions.
fn to_i512(amount: U256) -> I512 {
    I512::from_parts(false, amount.widen::<8>())
}

// ============================================================================
// JSON output, in the shape go-zenon-v1 `MarshalGenesisJSON` and the original node agree on
// ============================================================================

/// Writes the amount as a bare base-10 JSON number.
fn serialize_amount<S: Serializer>(val: &U256, serializer: S) -> Result<S::Ok, S::Error> {
    let raw = RawValue::from_string(val.to_dec_string()).map_err(serde::ser::Error::custom)?;
    serde::Serialize::serialize(&raw, serializer)
}

/// Writes balances with their keys in the order of the bech32 text, like Go sorts map keys.
fn serialize_balance_list<S: Serializer>(
    map: &BTreeMap<ZenonTokenStandard, U256>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Amount(#[serde(serialize_with = "serialize_amount")] U256);

    let entries: BTreeMap<String, U256> = map
        .iter()
        .map(|(zts, amount)| (zts.to_string(), *amount))
        .collect();
    let mut ser_map = serializer.serialize_map(Some(entries.len()))?;
    for (zts, amount) in entries {
        ser_map.serialize_entry(&zts, &Amount(amount))?;
    }
    ser_map.end()
}

/// Go JSON field names for `Vec<Option<definition::DelegationInfo>>`.
mod delegation_list_serde {
    use super::*;

    #[derive(Serialize)]
    #[serde(rename_all = "PascalCase")]
    struct WireDelegationInfo {
        backer: Address,
        name: GoString,
    }

    pub fn serialize<S: Serializer>(
        list: &[Option<DelegationInfo>],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let wrapped: Vec<Option<WireDelegationInfo>> = list
            .iter()
            .map(|opt| {
                opt.as_ref().map(|d| WireDelegationInfo {
                    backer: d.backer,
                    name: d.name.clone(),
                })
            })
            .collect();
        wrapped.serialize(serializer)
    }
}

/// Go JSON field names for `Vec<Option<definition::LegacyPillarEntry>>`.
mod legacy_list_serde {
    use super::*;

    #[derive(Serialize)]
    struct WireLegacyPillarEntry {
        #[serde(rename = "pillarCount")]
        pillar_count: u8,
        #[serde(rename = "keyIdHash")]
        key_id_hash: Hash,
    }

    pub fn serialize<S: Serializer>(
        list: &[Option<LegacyPillarEntry>],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let wrapped: Vec<Option<WireLegacyPillarEntry>> = list
            .iter()
            .map(|opt| {
                opt.map(|e| WireLegacyPillarEntry {
                    pillar_count: e.pillar_count,
                    key_id_hash: e.key_id_hash,
                })
            })
            .collect();
        wrapped.serialize(serializer)
    }
}

/// Go JSON field names for `Vec<Option<definition::Spork>>`.
mod spork_list_serde {
    use super::*;

    #[derive(Serialize)]
    struct WireSpork {
        #[serde(rename = "id")]
        id: Hash,
        #[serde(rename = "name")]
        name: GoString,
        #[serde(rename = "description")]
        description: GoString,
        #[serde(rename = "activated")]
        activated: bool,
        #[serde(rename = "enforcementHeight")]
        enforcement_height: u64,
    }

    pub fn serialize<S: Serializer>(
        list: &[Option<Spork>],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let wrapped: Vec<Option<WireSpork>> = list
            .iter()
            .map(|opt| {
                opt.as_ref().map(|s| WireSpork {
                    id: s.id,
                    name: s.name.clone(),
                    description: s.description.clone(),
                    activated: s.activated,
                    enforcement_height: s.enforcement_height,
                })
            })
            .collect();
        wrapped.serialize(serializer)
    }
}

// ============================================================================
// GenesisConfig & section types
// ============================================================================

/// JSON-serializable description of a network's initial state, consumed by [`crate::new_genesis`].
///
/// Mirrors Go `genesis.GenesisConfig`. All sections except `spork_config` and `extra_data` are
/// mandatory (see [`crate::check::check_fields_exist`]), and balances must agree with contract
/// sections (see [`crate::check::check_genesis`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisConfig {
    pub chain_identifier: u64,
    pub extra_data: String,
    pub genesis_timestamp_sec: i64,
    pub spork_address: Option<Address>,

    pub pillar_config: Option<PillarContractConfig>,
    pub token_config: Option<TokenContractConfig>,
    pub plasma_config: Option<PlasmaContractConfig>,
    pub swap_config: Option<SwapContractConfig>,
    pub spork_config: Option<SporkConfig>,

    pub genesis_blocks: Option<GenesisBlocksConfig>,
}

/// Pillar entry inside [`PillarContractConfig`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisPillarInfo {
    pub name: GoString,
    pub block_producing_address: Address,
    pub reward_withdraw_address: Address,
    pub stake_address: Address,
    #[serde(serialize_with = "serialize_amount")]
    pub amount: U256,
    pub registration_time: i64,
    pub revoke_time: i64,
    pub give_block_reward_percentage: u8,
    pub give_delegate_reward_percentage: u8,
    pub pillar_type: u8,
}

impl GenesisPillarInfo {
    /// Converts to the contract definition.
    #[must_use]
    pub fn to_definition(&self) -> PillarInfo {
        PillarInfo {
            name: self.name.clone(),
            block_producing_address: self.block_producing_address,
            reward_withdraw_address: self.reward_withdraw_address,
            stake_address: self.stake_address,
            amount: to_i512(self.amount),
            registration_time: self.registration_time,
            revoke_time: self.revoke_time,
            give_block_reward_percentage: self.give_block_reward_percentage,
            give_delegate_reward_percentage: self.give_delegate_reward_percentage,
            pillar_type: self.pillar_type,
        }
    }
}

/// Seeds the pillar embedded contract (`genesis.PillarContractConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PillarContractConfig {
    pub pillars: Vec<Option<GenesisPillarInfo>>,
    #[serde(with = "delegation_list_serde")]
    pub delegations: Vec<Option<DelegationInfo>>,
    #[serde(with = "legacy_list_serde")]
    pub legacy_entries: Vec<Option<LegacyPillarEntry>>,
}

/// Token entry inside [`TokenContractConfig`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GenesisTokenInfo {
    #[serde(rename = "owner")]
    pub owner: Address,
    #[serde(rename = "tokenName")]
    pub token_name: GoString,
    #[serde(rename = "tokenSymbol")]
    pub token_symbol: GoString,
    #[serde(rename = "tokenDomain")]
    pub token_domain: GoString,
    #[serde(rename = "totalSupply", serialize_with = "serialize_amount")]
    pub total_supply: U256,
    #[serde(rename = "maxSupply", serialize_with = "serialize_amount")]
    pub max_supply: U256,
    #[serde(rename = "decimals")]
    pub decimals: u8,
    #[serde(rename = "isMintable")]
    pub is_mintable: bool,
    #[serde(rename = "isBurnable")]
    pub is_burnable: bool,
    #[serde(rename = "isUtility")]
    pub is_utility: bool,
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
}

impl GenesisTokenInfo {
    /// Converts to the contract definition.
    #[must_use]
    pub fn to_definition(&self) -> TokenInfo {
        TokenInfo {
            owner: self.owner,
            token_name: self.token_name.clone(),
            token_symbol: self.token_symbol.clone(),
            token_domain: self.token_domain.clone(),
            total_supply: to_i512(self.total_supply),
            max_supply: to_i512(self.max_supply),
            decimals: self.decimals,
            is_mintable: self.is_mintable,
            is_burnable: self.is_burnable,
            is_utility: self.is_utility,
            token_standard: self.token_standard,
        }
    }
}

/// Seeds the token embedded contract (`genesis.TokenContractConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct TokenContractConfig {
    pub tokens: Vec<Option<GenesisTokenInfo>>,
}

/// Fusion entry inside [`PlasmaContractConfig`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GenesisFusionInfo {
    #[serde(rename = "owner")]
    pub owner: Address,
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "amount", serialize_with = "serialize_amount")]
    pub amount: U256,
    #[serde(rename = "withdrawHeight")]
    pub expiration_height: u64,
    #[serde(rename = "beneficiaryAddress")]
    pub beneficiary: Address,
}

impl GenesisFusionInfo {
    /// Converts to the contract definition.
    #[must_use]
    pub fn to_definition(&self) -> FusionInfo {
        FusionInfo {
            owner: self.owner,
            id: self.id,
            amount: to_i512(self.amount),
            expiration_height: self.expiration_height,
            beneficiary: self.beneficiary,
        }
    }
}

/// Seeds the plasma embedded contract (`genesis.PlasmaContractConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PlasmaContractConfig {
    pub fusions: Vec<Option<GenesisFusionInfo>>,
    /// Initial Dynamic Plasma variables stored in the plasma contract at height 1. Left out of
    /// the genesis state and of the JSON when absent; refused on Alphanet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variables: Option<PlasmaVariables>,
}

/// Swap entry inside [`SwapContractConfig`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GenesisSwapAssets {
    #[serde(rename = "keyIdHash")]
    pub key_id_hash: Hash,
    #[serde(rename = "znn", serialize_with = "serialize_amount")]
    pub znn: U256,
    #[serde(rename = "qsr", serialize_with = "serialize_amount")]
    pub qsr: U256,
}

impl GenesisSwapAssets {
    /// Converts to the contract definition.
    #[must_use]
    pub fn to_definition(&self) -> SwapAssets {
        SwapAssets {
            key_id_hash: self.key_id_hash,
            znn: to_i512(self.znn),
            qsr: to_i512(self.qsr),
        }
    }
}

/// Seeds the swap embedded contract (`genesis.SwapContractConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct SwapContractConfig {
    pub entries: Vec<Option<GenesisSwapAssets>>,
}

/// Lists every address that receives a genesis account block (`genesis.GenesisBlocksConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisBlocksConfig {
    pub blocks: Vec<Option<GenesisBlockConfig>>,
}

/// Assigns `address` its initial balance per ZTS token (`genesis.GenesisBlockConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisBlockConfig {
    pub address: Address,
    #[serde(serialize_with = "serialize_balance_list")]
    pub balance_list: BTreeMap<ZenonTokenStandard, U256>,
}

/// Lists sporks stored in the spork contract at genesis (`genesis.SporkConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct SporkConfig {
    #[serde(with = "spork_list_serde")]
    pub sporks: Vec<Option<Spork>>,
}
