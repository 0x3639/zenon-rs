//! Genesis configuration schema and file loader (go-zenon-v1 `internal/genesis/config.go`).

use std::collections::BTreeMap;
use std::fmt;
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
use zenon_common::errors::to_indented_json;
use zenon_common::go_fmt::go_quote_bytes;
use zenon_common::go_fs::go_read_file;
use zenon_common::go_json::MAX_AMOUNT_DIGITS;
use zenon_common::math::{I512, U256};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, ZenonTokenStandard};

use crate::check::check_genesis;
use crate::embedded_genesis::embedded_genesis;
use crate::errors::{GenesisError, GenesisErrorKind as Kind};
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
    let bytes = go_read_file(path.as_ref())
        .map_err(|err| GenesisError::from_message(Kind::ReadFile, err.to_string()))?;
    decode_genesis_config_json(&bytes)
}

/// Writes `config` the way go-zenon-v1 does (`genesis.MarshalGenesisJSON`). Like there, an empty
/// entry is an error, and an amount that [`decode_genesis_config_json`] would refuse. Whether the
/// config makes sense is up to [`check_genesis`].
pub fn marshal_genesis_json(config: &GenesisConfig) -> Result<String, GenesisError> {
    check_writable(config)?;
    Ok(to_indented_json(config, "  ").expect("every key is a string") + "\n")
}

/// The errors of go-zenon-v1 `MarshalGenesisJSON`, in its order.
fn check_writable(g: &GenesisConfig) -> Result<(), GenesisError> {
    let nil = |kind| move |i| GenesisError::with(kind, format_args!("nil at index {i}"));
    let at = |kind| move |i| GenesisError::at(kind, i);

    let sporks = g.spork_config.iter().flat_map(|config| &config.sporks);
    for spork in sporks.flat_map(|list| entries(list, nil(Kind::InvalidSpork))) {
        spork?;
    }
    if let Some(config) = &g.pillar_config {
        for delegation in entries(&config.delegations, at(Kind::InvalidDelegation)) {
            delegation?;
        }
        for entry in entries(&config.legacy_entries, at(Kind::InvalidLegacyPillar)) {
            entry?;
        }
        for pillar in entries(&config.pillars, nil(Kind::InvalidPillar)) {
            let pillar = pillar?;
            let name = go_quote_bytes(&pillar.name.0);
            check_digits(&pillar.amount, format_args!("pillar {name} amount"))?;
        }
    }
    if let Some(config) = &g.token_config {
        for token in entries(&config.tokens, at(Kind::InvalidToken)) {
            let token = token?;
            let zts = token.token_standard;
            check_digits(&token.total_supply, format_args!("token {zts} totalSupply"))?;
            check_digits(&token.max_supply, format_args!("token {zts} maxSupply"))?;
        }
    }
    if let Some(config) = &g.plasma_config {
        for fusion in entries(&config.fusions, nil(Kind::InvalidFusion)) {
            let fusion = fusion?;
            check_digits(&fusion.amount, format_args!("fusion {} amount", fusion.id))?;
        }
    }
    if let Some(config) = &g.swap_config {
        for entry in entries(&config.entries, nil(Kind::InvalidSwapEntry)) {
            let entry = entry?;
            let id = entry.key_id_hash;
            check_digits(&entry.znn, format_args!("swap {id} znn"))?;
            check_digits(&entry.qsr, format_args!("swap {id} qsr"))?;
        }
    }
    let blocks = g.genesis_blocks.iter();
    for block in blocks.flat_map(|config| entries(&config.blocks, at(Kind::NilGenesisBlock))) {
        let block = block?;
        for (zts, amount) in &block.balance_list {
            let what = format_args!("genesis block {} balance {zts}", block.address);
            check_digits(amount, what)?;
        }
    }
    Ok(())
}

/// The entries of `list`, with the error `empty` in place of an empty one.
fn entries<'a, T>(
    list: &'a [Option<T>],
    empty: impl Fn(usize) -> GenesisError + 'a,
) -> impl Iterator<Item = Result<&'a T, GenesisError>> {
    let list = list.iter().enumerate();
    list.map(move |(i, entry)| entry.as_ref().ok_or_else(|| empty(i)))
}

/// Refuses an amount with more digits than are read.
fn check_digits(amount: &U256, what: fmt::Arguments) -> Result<(), GenesisError> {
    if amount.to_dec_string().len() <= MAX_AMOUNT_DIGITS {
        return Ok(());
    }
    let reason = GenesisError::with(Kind::InvalidAmount, "jsonx: amount exceeds maximum digits");
    Err(GenesisError::from_message(
        Kind::InvalidAmount,
        format!("{what}: {reason}"),
    ))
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
// JSON output, in the shape of go-zenon-v1 `MarshalGenesisJSON`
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

/// Writes contract definitions with the names that they have in a genesis file.
fn serialize_entries<'a, T, W: Serialize, S: Serializer>(
    list: &'a [Option<T>],
    entry: impl Fn(&'a T) -> W,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(list.iter().map(|info| info.as_ref().map(&entry)))
}

fn serialize_delegations<S: Serializer>(
    list: &[Option<DelegationInfo>],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "PascalCase")]
    struct Entry<'a> {
        name: &'a GoString,
        backer: Address,
    }
    serialize_entries(
        list,
        |info| Entry {
            name: &info.name,
            backer: info.backer,
        },
        serializer,
    )
}

fn serialize_legacy_entries<S: Serializer>(
    list: &[Option<LegacyPillarEntry>],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Entry {
        #[serde(rename = "KeyIdHash")]
        key_id_hash: Hash,
        #[serde(rename = "pillarCount")]
        pillar_count: u8,
    }
    serialize_entries(
        list,
        |info| Entry {
            key_id_hash: info.key_id_hash,
            pillar_count: info.pillar_count,
        },
        serializer,
    )
}

fn serialize_sporks<S: Serializer>(
    list: &Option<Vec<Option<Spork>>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "PascalCase")]
    struct Entry<'a> {
        id: Hash,
        name: &'a GoString,
        description: &'a GoString,
        activated: bool,
        enforcement_height: u64,
    }
    let Some(list) = list else {
        return serializer.serialize_none();
    };
    serialize_entries(
        list,
        |spork| Entry {
            id: spork.id,
            name: &spork.name,
            description: &spork.description,
            activated: spork.activated,
            enforcement_height: spork.enforcement_height,
        },
        serializer,
    )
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spork_address: Option<Address>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub pillar_config: Option<PillarContractConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_config: Option<TokenContractConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plasma_config: Option<PlasmaContractConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_config: Option<SwapContractConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spork_config: Option<SporkConfig>,

    #[serde(serialize_with = "serialize_blocks")]
    pub genesis_blocks: Option<GenesisBlocksConfig>,
}

/// Writes an empty list also for no list.
fn serialize_blocks<S: Serializer>(
    config: &Option<GenesisBlocksConfig>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let none = GenesisBlocksConfig::default();
    config.as_ref().unwrap_or(&none).serialize(serializer)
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
    #[serde(
        serialize_with = "serialize_delegations",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub delegations: Vec<Option<DelegationInfo>>,
    #[serde(
        serialize_with = "serialize_legacy_entries",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub legacy_entries: Vec<Option<LegacyPillarEntry>>,
}

/// Token entry inside [`TokenContractConfig`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisTokenInfo {
    pub owner: Address,
    pub token_name: GoString,
    pub token_symbol: GoString,
    pub token_domain: GoString,
    #[serde(serialize_with = "serialize_amount")]
    pub total_supply: U256,
    #[serde(serialize_with = "serialize_amount")]
    pub max_supply: U256,
    pub decimals: u8,
    pub is_mintable: bool,
    pub is_burnable: bool,
    pub is_utility: bool,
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
#[serde(rename_all = "PascalCase")]
pub struct GenesisFusionInfo {
    pub owner: Address,
    pub id: Hash,
    #[serde(serialize_with = "serialize_amount")]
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
#[serde(rename_all = "PascalCase")]
pub struct GenesisSwapAssets {
    pub key_id_hash: Hash,
    #[serde(serialize_with = "serialize_amount")]
    pub znn: U256,
    #[serde(serialize_with = "serialize_amount")]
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
    /// `None` is Go's nil slice, which is written as `null`.
    #[serde(serialize_with = "serialize_sporks")]
    pub sporks: Option<Vec<Option<Spork>>>,
}
