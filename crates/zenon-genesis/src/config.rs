//! Genesis configuration schema and JSON file loader.
//!
//! 1:1 port of Go `chain/genesis/config.go`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use zenon_abi::abi::GoString;
use zenon_abi::definition::{
    DelegationInfo, FusionInfo, LegacyPillarEntry, PillarInfo, PlasmaVariables, Spork, SwapAssets,
    TokenInfo,
};
use zenon_chain::store::Genesis;
use zenon_common::logs::targets;
use zenon_common::math::{WireInt, I512, U512};
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, ZenonTokenStandard};
use zenon_common::zerror;

use crate::check::check_genesis;
use crate::embedded_genesis::{embedded_genesis_opt, EMBEDDED_GENESIS_JSON};
use crate::errors::GenesisError;
use crate::genesis::new_genesis_with_params;

/// Builds the genesis from the alphanet config embedded in the binary (see
/// `embedded_genesis.json`), or returns [`GenesisError::NoEmbeddedGenesis`] if none is embedded.
///
/// Mirrors Go `genesis.MakeEmbeddedGenesisConfig`. The embedded config is trusted and not
/// re-validated at startup.
pub fn make_embedded_genesis_config() -> Result<Arc<dyn Genesis>, GenesisError> {
    make_embedded_genesis_config_with_params(Arc::new(ProtocolParams::default()))
}

/// Parameterized variant of [`make_embedded_genesis_config`] threading explicit [`ProtocolParams`].
pub fn make_embedded_genesis_config_with_params(
    params: Arc<ProtocolParams>,
) -> Result<Arc<dyn Genesis>, GenesisError> {
    if EMBEDDED_GENESIS_JSON.is_empty() {
        return Err(GenesisError::NoEmbeddedGenesis);
    }
    let Some(cfg) = embedded_genesis_opt() else {
        return Err(GenesisError::NoEmbeddedGenesis);
    };
    Ok(new_genesis_with_params(cfg, params))
}

/// Decodes a [`GenesisConfig`] from raw JSON bytes using exact Go `json.NewDecoder.Decode`
/// semantics:
///
/// - Truncated / empty JSON (EOF mid-document) returns [`GenesisError::IncompleteGenesisJson`].
/// - Malformed JSON syntax, nesting depth `> 10_000`, or type errors return
///   [`GenesisError::InvalidGenesisJson`].
/// - Case-insensitive Unicode simple-fold keys, duplicate key merging, `-0` on signed/`*big.Int`
///   fields, invalid UTF-8 / lone UTF-16 surrogate replacement with `U+FFFD`, and strict
///   struct-as-object checks all match Go `encoding/json` 1:1.
/// - Top-level `null` leaves a zero [`GenesisConfig::default`] (which `check_genesis` rejects).
pub fn decode_genesis_config_json(bytes: &[u8]) -> Result<GenesisConfig, GenesisError> {
    crate::json_decode::decode_genesis_config_json(bytes)
}

/// Decodes a [`GenesisConfig`] from the JSON file at `genesis_file`, validates it with
/// [`check_genesis`], and builds the genesis state from it (`genesis.ReadGenesisConfigFromFile`).
///
/// An empty path returns `Ok(None)` so the caller can fall back to the embedded genesis.
/// Open, decode, and validation failures are logged at error level with their reason and return
/// the corresponding [`GenesisError`] sentinel; a panic while building the state is caught,
/// logged, and returned as [`GenesisError::InvalidGenesisConfig`].
pub fn read_genesis_config_from_file(
    genesis_file: impl AsRef<Path>,
) -> Result<Option<Arc<dyn Genesis>>, GenesisError> {
    read_genesis_config_from_file_with_params(genesis_file, Arc::new(ProtocolParams::default()))
}

/// Parameterized variant of [`read_genesis_config_from_file`] threading explicit [`ProtocolParams`].
pub fn read_genesis_config_from_file_with_params(
    genesis_file: impl AsRef<Path>,
    params: Arc<ProtocolParams>,
) -> Result<Option<Arc<dyn Genesis>>, GenesisError> {
    let path = genesis_file.as_ref();
    if path.as_os_str().is_empty() {
        return Ok(None);
    }

    let path_display = path.display().to_string();

    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(err) => {
            zerror!(
                target: targets::CHAIN,
                submodule = "genesis",
                method = "readGenesis",
                reason = %err,
                genesis_file = %path_display,
                "invalid genesis file"
            );
            return Err(GenesisError::InvalidGenesisPath);
        }
    };

    let mut bytes = Vec::new();
    if let Err(err) = file.read_to_end(&mut bytes) {
        zerror!(
            target: targets::CHAIN,
            submodule = "genesis",
            method = "readGenesis",
            reason = %err,
            genesis_file = %path_display,
            "invalid genesis file"
        );
        return Err(GenesisError::InvalidGenesisJson);
    }

    let config = match decode_genesis_config_json(&bytes) {
        Ok(cfg) => cfg,
        Err(err) => {
            zerror!(
                target: targets::CHAIN,
                submodule = "genesis",
                method = "readGenesis",
                reason = %err,
                genesis_file = %path_display,
                "invalid genesis file"
            );
            return Err(err);
        }
    };

    if let Err(err) = check_genesis(Some(&config)) {
        zerror!(
            target: targets::CHAIN,
            submodule = "genesis",
            method = "readGenesis",
            reason = %err,
            genesis_file = %path_display,
            "invalid genesis file"
        );
        return Err(GenesisError::InvalidGenesisConfig);
    }

    match catch_unwind(AssertUnwindSafe(|| {
        new_genesis_with_params(&config, params)
    })) {
        Ok(store) => Ok(Some(store)),
        Err(payload) => {
            let reason = zenon_common::errors::format_panic_payload(&*payload);
            zerror!(
                target: targets::CHAIN,
                submodule = "genesis",
                method = "readGenesis",
                reason = %reason,
                genesis_file = %path_display,
                "invalid genesis file"
            );
            Err(GenesisError::InvalidGenesisConfig)
        }
    }
}

/// Converts an optional [`WireInt`] into [`I512`] for definition synthesis (`to_definition()`),
/// supporting any value fitting in `I512` (including negative values on unchecked configs).
fn wire_opt_to_i512(val: Option<&WireInt>, subject: String) -> Result<I512, GenesisError> {
    let Some(w) = val else {
        return Err(GenesisError::NilAmount(subject));
    };
    match w {
        WireInt::Inline { neg, mag } => {
            let widened = mag.widen::<8>();
            Ok(I512::from_parts(*neg && !mag.is_zero(), widened))
        }
        WireInt::Oversized { neg, mag_be } => {
            let Some(mag) = U512::from_be_slice(mag_be) else {
                return Err(GenesisError::AmountOverflow(format!("{w} for {subject}")));
            };
            Ok(I512::from_parts(*neg && !mag.is_zero(), mag))
        }
    }
}

// ============================================================================
// Go-compatible JSON serde helpers for GenesisConfig
// ============================================================================

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

mod opt_wire_int_number {
    use super::*;

    pub fn serialize<S: Serializer>(
        val: &Option<WireInt>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match val {
            None => serializer.serialize_none(),
            Some(v) => {
                let raw =
                    RawValue::from_string(v.to_dec_string()).map_err(serde::ser::Error::custom)?;
                serde::Serialize::serialize(&raw, serializer)
            }
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<WireInt>, D::Error> {
        let raw: Box<RawValue> = Deserialize::deserialize(deserializer)?;
        let trimmed = raw.get().trim();
        if trimmed == "null" {
            return Ok(None);
        }
        if trimmed.starts_with('"') {
            return Err(serde::de::Error::custom(format!(
                "WireInt JSON field must be an unquoted integer, got string: {trimmed}"
            )));
        }
        WireInt::from_dec_str(trimmed)
            .map(Some)
            .map_err(|_| serde::de::Error::custom(format!("invalid WireInt JSON value: {trimmed}")))
    }
}

mod balance_list_serde {
    use super::*;

    struct OptWireIntSeed(Option<WireInt>);

    impl Serialize for OptWireIntSeed {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            opt_wire_int_number::serialize(&self.0, serializer)
        }
    }

    impl<'de> Deserialize<'de> for OptWireIntSeed {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            opt_wire_int_number::deserialize(deserializer).map(Self)
        }
    }

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<ZenonTokenStandard, Option<WireInt>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        // Match Go `encoding/json`: sort map keys lexicographically by their Bech32 string.
        let mut entries: Vec<(String, &Option<WireInt>)> = map
            .iter()
            .map(|(zts, amt)| (zts.to_string(), amt))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut ser_map = serializer.serialize_map(Some(entries.len()))?;
        for (k, v) in entries {
            ser_map.serialize_entry(&k, &OptWireIntSeed(v.clone()))?;
        }
        ser_map.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<ZenonTokenStandard, Option<WireInt>>, D::Error> {
        struct BalanceMapVisitor;

        impl<'de> Visitor<'de> for BalanceMapVisitor {
            type Value = BTreeMap<ZenonTokenStandard, Option<WireInt>>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map of token standards to integer amounts, or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(BTreeMap::new())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut map = BTreeMap::new();
                while let Some((k, v)) = access.next_entry::<String, OptWireIntSeed>()? {
                    let zts = ZenonTokenStandard::parse(&k).map_err(serde::de::Error::custom)?;
                    map.insert(zts, v.0);
                }
                Ok(map)
            }
        }

        deserializer.deserialize_any(BalanceMapVisitor)
    }
}

/// Go-compatible wire helper for `Vec<Option<definition::DelegationInfo>>`.
mod delegation_list_serde {
    use super::*;

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct WireDelegationInfo {
        #[serde(default)]
        backer: Address,
        #[serde(default)]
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

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Option<DelegationInfo>>, D::Error> {
        let opt = Option::<Vec<Option<WireDelegationInfo>>>::deserialize(deserializer)?;
        Ok(opt
            .unwrap_or_default()
            .into_iter()
            .map(|item| {
                item.map(|w| DelegationInfo {
                    backer: w.backer,
                    name: w.name,
                })
            })
            .collect())
    }
}

/// Go-compatible wire helper for `Vec<Option<definition::LegacyPillarEntry>>`.
mod legacy_list_serde {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct WireLegacyPillarEntry {
        #[serde(
            rename = "pillarCount",
            default,
            deserialize_with = "deserialize_null_default"
        )]
        pillar_count: u8,
        #[serde(rename = "keyIdHash", default)]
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

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Option<LegacyPillarEntry>>, D::Error> {
        let opt = Option::<Vec<Option<WireLegacyPillarEntry>>>::deserialize(deserializer)?;
        Ok(opt
            .unwrap_or_default()
            .into_iter()
            .map(|item| {
                item.map(|w| LegacyPillarEntry {
                    pillar_count: w.pillar_count,
                    key_id_hash: w.key_id_hash,
                })
            })
            .collect())
    }
}

/// Go-compatible wire helper for `Vec<Option<definition::Spork>>`.
mod spork_list_serde {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct WireSpork {
        #[serde(rename = "id", default)]
        id: Hash,
        #[serde(rename = "name", default)]
        name: GoString,
        #[serde(rename = "description", default)]
        description: GoString,
        #[serde(
            rename = "activated",
            default,
            deserialize_with = "deserialize_null_default"
        )]
        activated: bool,
        #[serde(
            rename = "enforcementHeight",
            default,
            deserialize_with = "deserialize_null_default"
        )]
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

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Option<Spork>>, D::Error> {
        let opt = Option::<Vec<Option<WireSpork>>>::deserialize(deserializer)?;
        Ok(opt
            .unwrap_or_default()
            .into_iter()
            .map(|item| {
                item.map(|w| Spork {
                    id: w.id,
                    name: w.name,
                    description: w.description,
                    activated: w.activated,
                    enforcement_height: w.enforcement_height,
                })
            })
            .collect())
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisConfig {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub chain_identifier: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub extra_data: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub genesis_timestamp_sec: i64,
    #[serde(default)]
    pub spork_address: Option<Address>,

    #[serde(default)]
    pub pillar_config: Option<PillarContractConfig>,
    #[serde(default)]
    pub token_config: Option<TokenContractConfig>,
    #[serde(default)]
    pub plasma_config: Option<PlasmaContractConfig>,
    #[serde(default)]
    pub swap_config: Option<SwapContractConfig>,
    #[serde(default)]
    pub spork_config: Option<SporkConfig>,

    #[serde(default)]
    pub genesis_blocks: Option<GenesisBlocksConfig>,
}

/// Pillar entry inside [`PillarContractConfig`], preserving Go's nullable `Amount` (`*big.Int`)
/// via `Option<WireInt>` for exact [`check_genesis`] validation parity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisPillarInfo {
    #[serde(default)]
    pub name: GoString,
    #[serde(default)]
    pub block_producing_address: Address,
    #[serde(default)]
    pub reward_withdraw_address: Address,
    #[serde(default)]
    pub stake_address: Address,
    #[serde(default, with = "opt_wire_int_number")]
    pub amount: Option<WireInt>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub registration_time: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub revoke_time: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub give_block_reward_percentage: u8,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub give_delegate_reward_percentage: u8,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pillar_type: u8,
}

impl GenesisPillarInfo {
    /// Converts to [`PillarInfo`], returning [`GenesisError::NilAmount`] if `amount` is `None`.
    pub fn try_to_definition(&self) -> Result<PillarInfo, GenesisError> {
        let amount = wire_opt_to_i512(self.amount.as_ref(), format!("pillar {:?}", self.name))?;
        Ok(PillarInfo {
            name: self.name.clone(),
            block_producing_address: self.block_producing_address,
            reward_withdraw_address: self.reward_withdraw_address,
            stake_address: self.stake_address,
            amount,
            registration_time: self.registration_time,
            revoke_time: self.revoke_time,
            give_block_reward_percentage: self.give_block_reward_percentage,
            give_delegate_reward_percentage: self.give_delegate_reward_percentage,
            pillar_type: self.pillar_type,
        })
    }

    /// Converts to [`PillarInfo`], panicking if `amount` is `None` or overflows `I512`.
    pub fn to_definition(&self) -> PillarInfo {
        self.try_to_definition()
            .expect("genesis pillar info has nil or invalid amount")
    }
}

impl From<PillarInfo> for GenesisPillarInfo {
    fn from(p: PillarInfo) -> Self {
        Self {
            name: p.name,
            block_producing_address: p.block_producing_address,
            reward_withdraw_address: p.reward_withdraw_address,
            stake_address: p.stake_address,
            amount: Some(WireInt::from_i512(p.amount)),
            registration_time: p.registration_time,
            revoke_time: p.revoke_time,
            give_block_reward_percentage: p.give_block_reward_percentage,
            give_delegate_reward_percentage: p.give_delegate_reward_percentage,
            pillar_type: p.pillar_type,
        }
    }
}

/// Seeds the pillar embedded contract (`genesis.PillarContractConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PillarContractConfig {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pillars: Vec<Option<GenesisPillarInfo>>,
    #[serde(default, with = "delegation_list_serde")]
    pub delegations: Vec<Option<DelegationInfo>>,
    #[serde(default, with = "legacy_list_serde")]
    pub legacy_entries: Vec<Option<LegacyPillarEntry>>,
}

/// Token entry inside [`TokenContractConfig`], preserving Go's nullable `TotalSupply` and
/// `MaxSupply` (`*big.Int`) via `Option<WireInt>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenesisTokenInfo {
    #[serde(rename = "owner", default)]
    pub owner: Address,
    #[serde(rename = "tokenName", default)]
    pub token_name: GoString,
    #[serde(rename = "tokenSymbol", default)]
    pub token_symbol: GoString,
    #[serde(rename = "tokenDomain", default)]
    pub token_domain: GoString,
    #[serde(rename = "totalSupply", default, with = "opt_wire_int_number")]
    pub total_supply: Option<WireInt>,
    #[serde(rename = "maxSupply", default, with = "opt_wire_int_number")]
    pub max_supply: Option<WireInt>,
    #[serde(
        rename = "decimals",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub decimals: u8,
    #[serde(
        rename = "isMintable",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub is_mintable: bool,
    #[serde(
        rename = "isBurnable",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub is_burnable: bool,
    #[serde(
        rename = "isUtility",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub is_utility: bool,
    #[serde(rename = "tokenStandard", default)]
    pub token_standard: ZenonTokenStandard,
}

impl GenesisTokenInfo {
    /// Converts to [`TokenInfo`], returning [`GenesisError::NilAmount`] if a supply is `None`.
    pub fn try_to_definition(&self) -> Result<TokenInfo, GenesisError> {
        let total_supply = wire_opt_to_i512(
            self.total_supply.as_ref(),
            format!("TotalSupply of {}", self.token_standard),
        )?;
        let max_supply = wire_opt_to_i512(
            self.max_supply.as_ref(),
            format!("MaxSupply of {}", self.token_standard),
        )?;
        Ok(TokenInfo {
            owner: self.owner,
            token_name: self.token_name.clone(),
            token_symbol: self.token_symbol.clone(),
            token_domain: self.token_domain.clone(),
            total_supply,
            max_supply,
            decimals: self.decimals,
            is_mintable: self.is_mintable,
            is_burnable: self.is_burnable,
            is_utility: self.is_utility,
            token_standard: self.token_standard,
        })
    }

    /// Converts to [`TokenInfo`], panicking if a supply field is `None` or invalid.
    pub fn to_definition(&self) -> TokenInfo {
        self.try_to_definition()
            .expect("genesis token info has nil or invalid supply")
    }
}

impl From<TokenInfo> for GenesisTokenInfo {
    fn from(t: TokenInfo) -> Self {
        Self {
            owner: t.owner,
            token_name: t.token_name,
            token_symbol: t.token_symbol,
            token_domain: t.token_domain,
            total_supply: Some(WireInt::from_i512(t.total_supply)),
            max_supply: Some(WireInt::from_i512(t.max_supply)),
            decimals: t.decimals,
            is_mintable: t.is_mintable,
            is_burnable: t.is_burnable,
            is_utility: t.is_utility,
            token_standard: t.token_standard,
        }
    }
}

/// Seeds the token embedded contract (`genesis.TokenContractConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TokenContractConfig {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tokens: Vec<Option<GenesisTokenInfo>>,
}

/// Fusion entry inside [`PlasmaContractConfig`], preserving Go's nullable `Amount` (`*big.Int`)
/// via `Option<WireInt>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenesisFusionInfo {
    #[serde(rename = "owner", default)]
    pub owner: Address,
    #[serde(rename = "id", default)]
    pub id: Hash,
    #[serde(rename = "amount", default, with = "opt_wire_int_number")]
    pub amount: Option<WireInt>,
    #[serde(
        rename = "withdrawHeight",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub expiration_height: u64,
    #[serde(rename = "beneficiaryAddress", default)]
    pub beneficiary: Address,
}

impl GenesisFusionInfo {
    /// Converts to [`FusionInfo`], returning [`GenesisError::NilAmount`] if `amount` is `None`.
    pub fn try_to_definition(&self) -> Result<FusionInfo, GenesisError> {
        let amount = wire_opt_to_i512(self.amount.as_ref(), format!("fusion {}", self.id))?;
        Ok(FusionInfo {
            owner: self.owner,
            id: self.id,
            amount,
            expiration_height: self.expiration_height,
            beneficiary: self.beneficiary,
        })
    }

    /// Converts to [`FusionInfo`], panicking if `amount` is `None` or invalid.
    pub fn to_definition(&self) -> FusionInfo {
        self.try_to_definition()
            .expect("genesis fusion info has nil or invalid amount")
    }
}

impl From<FusionInfo> for GenesisFusionInfo {
    fn from(f: FusionInfo) -> Self {
        Self {
            owner: f.owner,
            id: f.id,
            amount: Some(WireInt::from_i512(f.amount)),
            expiration_height: f.expiration_height,
            beneficiary: f.beneficiary,
        }
    }
}

/// Seeds the plasma embedded contract (`genesis.PlasmaContractConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PlasmaContractConfig {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub fusions: Vec<Option<GenesisFusionInfo>>,
    /// Initial Dynamic Plasma variables stored in the plasma contract at height 1. Left out of
    /// the genesis state and of the JSON when absent; refused on Alphanet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variables: Option<PlasmaVariables>,
}

/// Swap entry inside [`SwapContractConfig`], preserving Go's nullable `Znn` and `Qsr` (`*big.Int`)
/// via `Option<WireInt>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenesisSwapAssets {
    #[serde(rename = "keyIdHash", default)]
    pub key_id_hash: Hash,
    #[serde(rename = "znn", default, with = "opt_wire_int_number")]
    pub znn: Option<WireInt>,
    #[serde(rename = "qsr", default, with = "opt_wire_int_number")]
    pub qsr: Option<WireInt>,
}

impl GenesisSwapAssets {
    /// Converts to [`SwapAssets`], returning [`GenesisError::NilAmount`] if `znn` or `qsr` is `None`.
    pub fn try_to_definition(&self) -> Result<SwapAssets, GenesisError> {
        let znn = wire_opt_to_i512(
            self.znn.as_ref(),
            format!("znn of swap entry {}", self.key_id_hash),
        )?;
        let qsr = wire_opt_to_i512(
            self.qsr.as_ref(),
            format!("qsr of swap entry {}", self.key_id_hash),
        )?;
        Ok(SwapAssets {
            key_id_hash: self.key_id_hash,
            znn,
            qsr,
        })
    }

    /// Converts to [`SwapAssets`], panicking if `znn` or `qsr` is `None` or invalid.
    pub fn to_definition(&self) -> SwapAssets {
        self.try_to_definition()
            .expect("genesis swap assets has nil or invalid amount")
    }
}

impl From<SwapAssets> for GenesisSwapAssets {
    fn from(s: SwapAssets) -> Self {
        Self {
            key_id_hash: s.key_id_hash,
            znn: Some(WireInt::from_i512(s.znn)),
            qsr: Some(WireInt::from_i512(s.qsr)),
        }
    }
}

/// Seeds the swap embedded contract (`genesis.SwapContractConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SwapContractConfig {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub entries: Vec<Option<GenesisSwapAssets>>,
}

/// Lists every address that receives a genesis account block (`genesis.GenesisBlocksConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisBlocksConfig {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub blocks: Vec<Option<GenesisBlockConfig>>,
}

/// Assigns `address` its initial balance per ZTS token (`genesis.GenesisBlockConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenesisBlockConfig {
    #[serde(default)]
    pub address: Address,
    #[serde(default, with = "balance_list_serde")]
    pub balance_list: BTreeMap<ZenonTokenStandard, Option<WireInt>>,
}

/// Lists sporks stored in the spork contract at genesis (`genesis.SporkConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SporkConfig {
    #[serde(default, with = "spork_list_serde")]
    pub sporks: Vec<Option<Spork>>,
}
