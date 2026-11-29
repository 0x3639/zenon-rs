//! Bridge embedded-contract ABI, method params, network/token-pair/wrap/unwrap storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/bridge.go`.

use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::{big_int_to_bytes, join_bytes, uint32_to_bytes};
use zenon_common::crypto;
use zenon_common::db::{Db, DbError};
use zenon_common::errors::deal_with_err;
use zenon_common::params::ProtocolParams;
use zenon_common::types::{Address, Hash, ZenonTokenStandard, HASH_SIZE};

use crate::abi::{go_strings_to_lower, AbiContract, AbiType, AbiValue, GoString};
use crate::constants::{VmError, INITIAL_BRIDGE_ADMINISTRATOR, MIN_UNHALT_DURATION_IN_MOMENTUMS};

use super::error::DefinitionError;
use super::serde_helpers::bigint_string;

pub const JSON_BRIDGE: &str = r#"
	[
		{"type":"function","name":"WrapToken", "inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId","type":"uint32"},
			{"name":"toAddress","type":"string"}
		]},

		{"type":"function","name":"UpdateWrapRequest", "inputs":[
			{"name":"id","type":"hash"},
			{"name":"signature","type":"string"}
		]},

		{"type":"function","name":"SetNetwork", "inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId","type":"uint32"},
			{"name":"name","type":"string"},
			{"name":"contractAddress","type":"string"},
			{"name":"metadata","type":"string"}
		]},

		{"type":"function","name":"RemoveNetwork", "inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId","type":"uint32"}
		]},

		{"type":"function","name":"SetTokenPair","inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId","type":"uint32"},
			{"name":"tokenStandard","type":"tokenStandard"},
			{"name":"tokenAddress","type":"string"},
			{"name":"bridgeable","type":"bool"},
			{"name":"redeemable","type":"bool"},
			{"name":"owned","type":"bool"},
			{"name":"minAmount","type":"uint256"},
			{"name":"feePercentage","type":"uint32"},
			{"name":"redeemDelay","type":"uint32"},
			{"name":"metadata","type":"string"}
		]},

		{"type":"function","name":"SetNetworkMetadata","inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId","type":"uint32"},
			{"name":"metadata","type":"string"}
		]},

		{"type":"function","name":"RemoveTokenPair","inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId","type":"uint32"},
			{"name":"tokenStandard","type":"tokenStandard"},
			{"name":"tokenAddress","type":"string"}
		]},

		{"type":"function","name":"Halt","inputs":[
			{"name":"signature","type":"string"}
		]},

		{"type":"function","name":"Unhalt","inputs":[]},
		{"type":"function","name":"Emergency","inputs":[]},
		
		{"type":"function","name":"ChangeTssECDSAPubKey","inputs":[
			{"name":"pubKey","type":"string"},
			{"name":"oldPubKeySignature","type":"string"},
			{"name":"newPubKeySignature","type":"string"}
		]},

		{"type":"function","name":"ChangeAdministrator","inputs":[
			{"name":"administrator","type":"address"}
		]},
		
		{"type":"function","name":"ProposeAdministrator","inputs":[
			{"name":"address","type":"address"}
		]},

		{"type":"function","name":"SetAllowKeyGen","inputs":[
			{"name":"allowKeyGen","type":"bool"}
		]},

		{"type":"function","name":"SetRedeemDelay","inputs":[
			{"name":"redeemDelay","type":"uint64"}
		]},

		{"type":"function","name":"SetBridgeMetadata","inputs":[
			{"name":"metadata","type":"string"}
		]},

		{"type":"function","name":"UnwrapToken","inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId","type":"uint32"},
			{"name":"transactionHash","type":"hash"},
			{"name":"logIndex","type":"uint32"},
			{"name":"toAddress","type":"address"},
			{"name":"tokenAddress","type":"string"},
			{"name":"amount","type":"uint256"},
			{"name":"signature","type":"string"}
		]},

		{"type":"function","name":"RevokeUnwrapRequest","inputs":[
			{"name":"transactionHash","type":"hash"},
			{"name":"logIndex","type":"uint32"}
		]},

		{"type":"function","name":"Redeem","inputs":[
			{"name":"transactionHash","type":"hash"},
			{"name":"logIndex","type":"uint32"}
		]},

		{"type":"function","name":"NominateGuardians","inputs":[
			{"name":"guardians","type":"address[]"}
		]},

		{"type":"function","name":"SetOrchestratorInfo","inputs":[
			{"name":"windowSize","type":"uint64"},
			{"name":"keyGenThreshold","type":"uint32"},
			{"name":"confirmationsToFinality","type":"uint32"},
			{"name":"estimatedMomentumTime","type":"uint32"}
		]},

		{"type":"variable","name":"wrapRequest","inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId", "type":"uint32"},
			{"name":"toAddress","type":"string"},
			{"name":"tokenStandard","type":"tokenStandard"},
			{"name":"tokenAddress","type":"string"},
			{"name":"amount","type":"uint256"},
			{"name":"fee","type":"uint256"},
			{"name":"signature","type":"string"},
			{"name":"creationMomentumHeight","type":"uint64"}
		]},

		{"type":"variable","name":"requestPair","inputs":[
			{"name":"creationMomentumHeight","type":"uint64"}
		]},

		{"type":"variable","name":"unwrapRequest","inputs":[
			{"name":"registrationMomentumHeight","type":"uint64"},
			{"name":"networkClass","type":"uint32"},
			{"name":"chainId", "type":"uint32"},
			{"name":"toAddress","type":"address"},
			{"name":"tokenAddress","type":"string"},
			{"name":"tokenStandard","type":"tokenStandard"},
			{"name":"amount","type":"uint256"},
			{"name":"signature","type":"string"},
			{"name":"redeemed","type":"uint8"},
			{"name":"revoked","type":"uint8"}
		]},

		{"type":"variable","name":"bridgeInfo","inputs":[
			{"name":"administrator","type":"address"},
			{"name":"compressedTssECDSAPubKey","type":"string"},
			{"name":"decompressedTssECDSAPubKey","type":"string"},
			{"name":"allowKeyGen","type":"bool"},
			{"name":"halted","type":"bool"},
			{"name":"unhaltedAt","type":"uint64"},
			{"name":"unhaltDurationInMomentums","type":"uint64"},
			{"name":"tssNonce","type":"uint64"},
			{"name":"metadata","type":"string"}
		]},

		{"type":"variable","name":"orchestratorInfo","inputs":[
			{"name":"windowSize","type":"uint64"},
			{"name":"keyGenThreshold","type":"uint32"},
			{"name":"confirmationsToFinality","type":"uint32"},
			{"name":"estimatedMomentumTime","type":"uint32"},
			{"name":"allowKeyGenHeight","type":"uint64"}
		]},

		{"type":"variable","name":"networkInfo","inputs":[
			{"name":"networkClass","type":"uint32"},
			{"name":"id","type":"uint32"},
			{"name":"name","type":"string"},
			{"name":"contractAddress","type":"string"},
			{"name":"metadata","type":"string"},
			{"name":"tokenPairs","type":"bytes[]"}
		]},

		{"type":"variable","name":"tokenPair","inputs":[
			{"name":"tokenStandard","type":"tokenStandard"},
			{"name":"tokenAddress","type":"string"},
			{"name":"bridgeable","type":"bool"},
			{"name":"redeemable","type":"bool"},
			{"name":"owned","type":"bool"},
			{"name":"minAmount","type":"uint256"},
			{"name":"feePercentage","type":"uint32"},
			{"name":"redeemDelay","type":"uint32"},
			{"name":"metadata","type":"string"}
		]},

		{"type":"variable","name":"feeTokenPair","inputs":[
			{"name":"accumulatedFee","type":"uint256"}
		]}
	]"#;

pub const WRAP_TOKEN_METHOD_NAME: &str = "WrapToken";
pub const UPDATE_WRAP_REQUEST_METHOD_NAME: &str = "UpdateWrapRequest";
pub const UNWRAP_TOKEN_METHOD_NAME: &str = "UnwrapToken";
pub const REVOKE_UNWRAP_REQUEST_METHOD_NAME: &str = "RevokeUnwrapRequest";
pub const REDEEM_UNWRAP_METHOD_NAME: &str = "Redeem";
pub const SET_NETWORK_METHOD_NAME: &str = "SetNetwork";
pub const REMOVE_NETWORK_METHOD_NAME: &str = "RemoveNetwork";
pub const SET_TOKEN_PAIR_METHOD: &str = "SetTokenPair";
pub const REMOVE_TOKEN_PAIR_METHOD_NAME: &str = "RemoveTokenPair";
pub const HALT_METHOD_NAME: &str = "Halt";
pub const UNHALT_METHOD_NAME: &str = "Unhalt";
pub const SET_ALLOW_KEYGEN_METHOD_NAME: &str = "SetAllowKeyGen";
pub const CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME: &str = "ChangeTssECDSAPubKey";
pub const SET_ORCHESTRATOR_INFO_METHOD_NAME: &str = "SetOrchestratorInfo";
pub const SET_NETWORK_METADATA_METHOD_NAME: &str = "SetNetworkMetadata";
pub const SET_BRIDGE_METADATA_METHOD_NAME: &str = "SetBridgeMetadata";
pub const SET_REDEEM_DELAY_METHOD_NAME: &str = "SetRedeemDelay";

pub const REQUEST_PAIR_VARIABLE_NAME: &str = "requestPair";
pub const WRAP_REQUEST_VARIABLE_NAME: &str = "wrapRequest";
pub const UNWRAP_REQUEST_VARIABLE_NAME: &str = "unwrapRequest";
pub const BRIDGE_INFO_VARIABLE_NAME: &str = "bridgeInfo";
pub const ORCHESTRATOR_INFO_VARIABLE_NAME: &str = "orchestratorInfo";
pub const NETWORK_INFO_VARIABLE_NAME: &str = "networkInfo";
pub const FEE_TOKEN_PAIR_VARIABLE_NAME: &str = "feeTokenPair";
pub const TOKEN_PAIR_VARIABLE_NAME: &str = "tokenPair";

/// Parsed ABI of the bridge embedded contract (`definition.ABIBridge`).
pub static ABI_BRIDGE: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_BRIDGE));

pub const WRAP_TOKEN_REQUEST_KEY_PREFIX: [u8; 1] = [1];
pub const UNWRAP_TOKEN_REQUEST_KEY_PREFIX: [u8; 1] = [2];
pub const BRIDGE_INFO_KEY_PREFIX: [u8; 1] = [3];
pub const ORCHESTRATOR_INFO_KEY_PREFIX: [u8; 1] = [4];
pub const NETWORK_INFO_KEY_PREFIX: [u8; 1] = [5];
pub const REQUEST_PAIR_KEY_PREFIX: [u8; 1] = [6];
pub const FEE_TOKEN_PAIR_KEY_PREFIX: [u8; 1] = [7];

pub const NOM_CLASS: u32 = 1;
pub const EVM_CLASS: u32 = 2;

/// EVM-compatible ABI elementary types used when constructing TSS-signed bridge/liquidity messages.
pub static UINT256_TY: LazyLock<AbiType> =
    LazyLock::new(|| AbiType::new("uint256").expect("valid uint256"));
pub static ADDRESS_TY: LazyLock<AbiType> =
    LazyLock::new(|| AbiType::new("address").expect("valid address"));
pub static STRING_TY: LazyLock<AbiType> =
    LazyLock::new(|| AbiType::new("string").expect("valid string"));

/// Offset in a wrap-request key where the 32-byte request ID starts (`1` prefix byte + `19` decimal digits).
pub const WRAP_TOKEN_REQUEST_ID_OFFSET: usize = 20;

// === BridgeInfoVariable ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeInfoVariable {
    #[serde(rename = "administrator")]
    pub administrator: Address,
    #[serde(rename = "compressedTssECDSAPubKey")]
    pub compressed_tss_ecdsa_pub_key: GoString,
    #[serde(rename = "decompressedTssECDSAPubKey")]
    pub decompressed_tss_ecdsa_pub_key: GoString,
    #[serde(rename = "allowKeyGen")]
    pub allow_key_gen: bool,
    #[serde(rename = "halted")]
    pub halted: bool,
    #[serde(rename = "unhaltedAt")]
    pub unhalted_at: u64,
    #[serde(rename = "unhaltDurationInMomentums")]
    pub unhalt_duration_in_momentums: u64,
    #[serde(rename = "tssNonce")]
    pub tss_nonce: u64,
    #[serde(rename = "metadata")]
    pub metadata: GoString,
}

impl BridgeInfoVariable {
    pub fn defaults() -> Self {
        Self {
            administrator: INITIAL_BRIDGE_ADMINISTRATOR,
            compressed_tss_ecdsa_pub_key: GoString::new(),
            decompressed_tss_ecdsa_pub_key: GoString::new(),
            allow_key_gen: false,
            halted: false,
            unhalted_at: 0,
            unhalt_duration_in_momentums: MIN_UNHALT_DURATION_IN_MOMENTUMS,
            tss_nonce: 0,
            metadata: GoString::from("{}"),
        }
    }

    pub fn defaults_from_params(params: &ProtocolParams) -> Self {
        Self {
            administrator: params.initial_bridge_administrator,
            compressed_tss_ecdsa_pub_key: GoString::new(),
            decompressed_tss_ecdsa_pub_key: GoString::new(),
            allow_key_gen: false,
            halted: false,
            unhalted_at: 0,
            unhalt_duration_in_momentums: params.min_unhalt_duration_in_momentums,
            tss_nonce: 0,
            metadata: GoString::from("{}"),
        }
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            BRIDGE_INFO_VARIABLE_NAME,
            &[
                self.administrator.into(),
                AbiValue::from(&self.compressed_tss_ecdsa_pub_key),
                AbiValue::from(&self.decompressed_tss_ecdsa_pub_key),
                self.allow_key_gen.into(),
                self.halted.into(),
                self.unhalted_at.into(),
                self.unhalt_duration_in_momentums.into(),
                self.tss_nonce.into(),
                AbiValue::from(&self.metadata),
            ],
        )?;
        db.put(&BRIDGE_INFO_KEY_PREFIX, &data)?;
        Ok(())
    }
}

fn parse_bridge_info_variable(
    data: &[u8],
    defaults: BridgeInfoVariable,
) -> Result<BridgeInfoVariable, DefinitionError> {
    if data.is_empty() {
        return Ok(defaults);
    }
    let mut vals = ABI_BRIDGE
        .unpack_variable(BRIDGE_INFO_VARIABLE_NAME, data)?
        .into_iter();
    Ok(BridgeInfoVariable {
        administrator: vals.next().unwrap().into_address()?,
        compressed_tss_ecdsa_pub_key: vals.next().unwrap().into_go_string()?,
        decompressed_tss_ecdsa_pub_key: vals.next().unwrap().into_go_string()?,
        allow_key_gen: vals.next().unwrap().into_bool()?,
        halted: vals.next().unwrap().into_bool()?,
        unhalted_at: vals.next().unwrap().into_u64()?,
        unhalt_duration_in_momentums: vals.next().unwrap().into_u64()?,
        tss_nonce: vals.next().unwrap().into_u64()?,
        metadata: vals.next().unwrap().into_go_string()?,
    })
}

pub fn get_bridge_info_variable(db: &dyn Db) -> Result<BridgeInfoVariable, DefinitionError> {
    let data = db.get(&BRIDGE_INFO_KEY_PREFIX)?;
    parse_bridge_info_variable(&data, BridgeInfoVariable::defaults())
}

pub fn get_bridge_info_variable_with_params(
    db: &dyn Db,
    params: &ProtocolParams,
) -> Result<BridgeInfoVariable, DefinitionError> {
    let data = db.get(&BRIDGE_INFO_KEY_PREFIX)?;
    parse_bridge_info_variable(&data, BridgeInfoVariable::defaults_from_params(params))
}

// === NetworkInfo & TokenPair ===

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInfoVariable {
    pub network_class: u32,
    pub id: u32,
    pub name: GoString,
    pub contract_address: GoString,
    pub metadata: GoString,
    pub token_pairs: Vec<Vec<u8>>,
}

impl NetworkInfoVariable {
    pub fn key(&self) -> Vec<u8> {
        get_network_info_key(self.network_class, self.id)
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            NETWORK_INFO_VARIABLE_NAME,
            &[
                self.network_class.into(),
                self.id.into(),
                AbiValue::from(&self.name),
                AbiValue::from(&self.contract_address),
                AbiValue::from(&self.metadata),
                self.token_pairs.as_slice().into(),
            ],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPair {
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
    #[serde(rename = "tokenAddress")]
    pub token_address: GoString,
    #[serde(rename = "bridgeable")]
    pub bridgeable: bool,
    #[serde(rename = "redeemable")]
    pub redeemable: bool,
    #[serde(rename = "owned")]
    pub owned: bool,
    #[serde(rename = "minAmount", with = "bigint_string")]
    pub min_amount: BigInt,
    #[serde(rename = "feePercentage")]
    pub fee_percentage: u32,
    #[serde(rename = "redeemDelay")]
    pub redeem_delay: u32,
    #[serde(rename = "metadata")]
    pub metadata: GoString,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkInfo {
    #[serde(rename = "networkClass")]
    pub network_class: u32,
    #[serde(rename = "chainId")]
    pub id: u32,
    #[serde(rename = "name")]
    pub name: GoString,
    #[serde(rename = "contractAddress")]
    pub contract_address: GoString,
    #[serde(rename = "metadata")]
    pub metadata: GoString,
    /// `None` represents Go's `nil` slice (serializes as `"tokenPairs":null` for an absent
    /// network returned by [`get_network_info_variable`]), while `Some(vec)` serializes as a JSON
    /// array (`[]` / `[...]`).
    #[serde(rename = "tokenPairs")]
    pub token_pairs: Option<Vec<TokenPair>>,
}

impl NetworkInfo {
    /// Returns the token pairs as a slice (empty slice when `token_pairs` is `None`).
    #[inline]
    pub fn token_pairs_slice(&self) -> &[TokenPair] {
        self.token_pairs.as_deref().unwrap_or(&[])
    }
}

/// Key: `[5] || be_u32(network_class) || be_u32(chain_id)`.
pub fn get_network_info_key(network_class: u32, chain_id: u32) -> Vec<u8> {
    join_bytes(&[
        &NETWORK_INFO_KEY_PREFIX,
        &network_class.to_be_bytes(),
        &chain_id.to_be_bytes(),
    ])
}

fn parse_network_info_variable(data: &[u8]) -> Result<NetworkInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_BRIDGE
        .unpack_variable(NETWORK_INFO_VARIABLE_NAME, data)?
        .into_iter();
    let network_class = vals.next().unwrap().into_u32()?;
    let id = vals.next().unwrap().into_u32()?;
    let name = vals.next().unwrap().into_go_string()?;
    let contract_address = vals.next().unwrap().into_go_string()?;
    let metadata = vals.next().unwrap().into_go_string()?;
    let raw_pairs = vals.next().unwrap().into_vec_bytes()?;

    let mut token_pairs = Vec::new();
    for raw in raw_pairs {
        if let Ok(pvals) = ABI_BRIDGE.unpack_variable(TOKEN_PAIR_VARIABLE_NAME, &raw) {
            let mut it = pvals.into_iter();
            if let (
                Ok(token_standard),
                Ok(token_address),
                Ok(bridgeable),
                Ok(redeemable),
                Ok(owned),
                Ok(min_amount),
                Ok(fee_percentage),
                Ok(redeem_delay),
                Ok(pair_metadata),
            ) = (
                it.next().unwrap().into_token_standard(),
                it.next().unwrap().into_go_string(),
                it.next().unwrap().into_bool(),
                it.next().unwrap().into_bool(),
                it.next().unwrap().into_bool(),
                it.next().unwrap().into_big_int(),
                it.next().unwrap().into_u32(),
                it.next().unwrap().into_u32(),
                it.next().unwrap().into_go_string(),
            ) {
                token_pairs.push(TokenPair {
                    token_standard,
                    token_address,
                    bridgeable,
                    redeemable,
                    owned,
                    min_amount,
                    fee_percentage,
                    redeem_delay,
                    metadata: pair_metadata,
                });
            }
        }
    }

    Ok(NetworkInfo {
        network_class,
        id,
        name,
        contract_address,
        metadata,
        token_pairs: Some(token_pairs),
    })
}

pub fn encode_network_info(info: &NetworkInfo) -> Result<NetworkInfoVariable, DefinitionError> {
    let pairs = info.token_pairs_slice();
    let mut token_pairs = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let encoded = ABI_BRIDGE.pack_variable(
            TOKEN_PAIR_VARIABLE_NAME,
            &[
                pair.token_standard.into(),
                AbiValue::from(&pair.token_address),
                pair.bridgeable.into(),
                pair.redeemable.into(),
                pair.owned.into(),
                AbiValue::from(&pair.min_amount),
                pair.fee_percentage.into(),
                pair.redeem_delay.into(),
                AbiValue::from(&pair.metadata),
            ],
        )?;
        token_pairs.push(encoded);
    }
    Ok(NetworkInfoVariable {
        network_class: info.network_class,
        id: info.id,
        name: info.name.clone(),
        contract_address: info.contract_address.clone(),
        metadata: info.metadata.clone(),
        token_pairs,
    })
}

pub fn get_network_info_variable(
    db: &dyn Db,
    network_class: u32,
    chain_id: u32,
) -> Result<NetworkInfo, DefinitionError> {
    let data = db.get(&get_network_info_key(network_class, chain_id))?;
    match parse_network_info_variable(&data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(NetworkInfo {
            network_class: 0,
            id: 0,
            name: GoString::new(),
            contract_address: GoString::new(),
            metadata: GoString::from("{}"),
            token_pairs: None,
        }),
        other => other,
    }
}

pub fn get_network_list(db: &dyn Db) -> Result<Vec<NetworkInfo>, DefinitionError> {
    let mut iterator = db.new_iterator(&NETWORK_INFO_KEY_PREFIX);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                deal_with_err(Err::<(), _>(err));
            }
            break;
        }
        let val = iterator.value().unwrap_or(&[]);
        if let Ok(info) = parse_network_info_variable(val) {
            list.push(info);
        }
    }
    iterator.release();
    Ok(list)
}

/// Returns the token pair of `zts` on `(network_class, chain_id)`, or `DbError::NotFound`
/// (matching Go `leveldb.ErrNotFound`, NOT `ErrDataNonExistent`).
pub fn get_token_pair_variable(
    db: &dyn Db,
    network_class: u32,
    chain_id: u32,
    zts: ZenonTokenStandard,
) -> Result<TokenPair, DefinitionError> {
    let network_info = get_network_info_variable(db, network_class, chain_id)?;
    for pair in network_info.token_pairs.into_iter().flatten() {
        if pair.token_standard == zts {
            return Ok(pair);
        }
    }
    Err(DefinitionError::Db(DbError::NotFound))
}

// === ZtsFeesInfo ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZtsFeesInfo {
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
    #[serde(rename = "accumulatedFee", with = "bigint_string")]
    pub accumulated_fee: BigInt,
}

impl ZtsFeesInfo {
    pub fn key(&self) -> Vec<u8> {
        join_bytes(&[&FEE_TOKEN_PAIR_KEY_PREFIX, self.token_standard.bytes()])
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            FEE_TOKEN_PAIR_VARIABLE_NAME,
            &[AbiValue::from(&self.accumulated_fee)],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

fn parse_zts_fees_info_variable(key: &[u8], data: &[u8]) -> Result<ZtsFeesInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_BRIDGE
        .unpack_variable(FEE_TOKEN_PAIR_VARIABLE_NAME, data)?
        .into_iter();
    let accumulated_fee = vals.next().unwrap().into_big_int()?;
    let token_standard = key
        .get(1..)
        .and_then(|s| ZenonTokenStandard::from_bytes(s).ok())
        .ok_or(VmError::InvalidTokenOrAmount)?;
    Ok(ZtsFeesInfo {
        token_standard,
        accumulated_fee,
    })
}

pub fn get_zts_fees_info_variable(
    db: &dyn Db,
    token_standard: ZenonTokenStandard,
) -> Result<ZtsFeesInfo, DefinitionError> {
    let key = join_bytes(&[&FEE_TOKEN_PAIR_KEY_PREFIX, token_standard.bytes()]);
    let data = db.get(&key)?;
    match parse_zts_fees_info_variable(&key, &data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(ZtsFeesInfo {
            token_standard,
            accumulated_fee: BigInt::ZERO,
        }),
        other => other,
    }
}

// === RequestPair ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestPair {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "creationMomentumHeight")]
    pub creation_momentum_height: u64,
}

impl RequestPair {
    pub fn key(&self) -> Vec<u8> {
        get_request_pair_key(self.id)
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            REQUEST_PAIR_VARIABLE_NAME,
            &[self.creation_momentum_height.into()],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }
}

pub fn get_request_pair_key(id: Hash) -> Vec<u8> {
    join_bytes(&[&REQUEST_PAIR_KEY_PREFIX, id.bytes()])
}

fn parse_request_pair(data: &[u8], key: &[u8]) -> Result<RequestPair, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_BRIDGE
        .unpack_variable(REQUEST_PAIR_VARIABLE_NAME, data)?
        .into_iter();
    let creation_momentum_height = vals.next().unwrap().into_u64()?;
    let id = Hash::from_bytes(key.get(1..).unwrap_or(&[]))?;
    Ok(RequestPair {
        id,
        creation_momentum_height,
    })
}

pub fn get_request_pair_by_id(db: &dyn Db, id: Hash) -> Result<RequestPair, DefinitionError> {
    let key = get_request_pair_key(id);
    let data = db.get(&key)?;
    parse_request_pair(&data, &key)
}

// === WrapTokenRequest ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrapTokenRequest {
    #[serde(rename = "networkClass")]
    pub network_class: u32,
    #[serde(rename = "chainId")]
    pub chain_id: u32,
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "toAddress")]
    pub to_address: GoString,
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
    #[serde(rename = "tokenAddress")]
    pub token_address: GoString,
    #[serde(rename = "amount", with = "bigint_string")]
    pub amount: BigInt,
    #[serde(rename = "fee", with = "bigint_string")]
    pub fee: BigInt,
    #[serde(rename = "signature")]
    pub signature: GoString,
    #[serde(rename = "creationMomentumHeight")]
    pub creation_momentum_height: u64,
}

impl WrapTokenRequest {
    pub fn key(&self) -> Vec<u8> {
        get_wrap_token_request_key(self.creation_momentum_height, self.id)
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            WRAP_REQUEST_VARIABLE_NAME,
            &[
                self.network_class.into(),
                self.chain_id.into(),
                AbiValue::from(&self.to_address),
                self.token_standard.into(),
                AbiValue::from(&self.token_address),
                AbiValue::from(&self.amount),
                AbiValue::from(&self.fee),
                AbiValue::from(&self.signature),
                self.creation_momentum_height.into(),
            ],
        )?;
        let pair = ABI_BRIDGE.pack_variable(
            REQUEST_PAIR_VARIABLE_NAME,
            &[self.creation_momentum_height.into()],
        )?;
        db.put(&get_request_pair_key(self.id), &pair)?;
        db.put(&self.key(), &data)?;
        Ok(())
    }
}

/// Key: `[1] || ASCII(int64(i64::MAX - creation_momentum_height)) || id[32]`.
pub fn get_wrap_token_request_key(creation_momentum_height: u64, id: Hash) -> Vec<u8> {
    let complement = (i64::MAX as u64).wrapping_sub(creation_momentum_height) as i64;
    let height_str = complement.to_string();
    join_bytes(&[
        &WRAP_TOKEN_REQUEST_KEY_PREFIX,
        height_str.as_bytes(),
        id.bytes(),
    ])
}

fn check_wrap_token_request_key(key: &[u8]) -> Result<(), DefinitionError> {
    if key.len() < WRAP_TOKEN_REQUEST_ID_OFFSET {
        return Err(DefinitionError::MalformedRequestKey);
    }
    Hash::from_bytes(&key[WRAP_TOKEN_REQUEST_ID_OFFSET..])?;
    Ok(())
}

pub fn parse_wrap_token_request(
    key: &[u8],
    value: &[u8],
) -> Result<WrapTokenRequest, DefinitionError> {
    if value.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    if key.len() < WRAP_TOKEN_REQUEST_ID_OFFSET {
        return Err(DefinitionError::MalformedRequestKey);
    }
    let mut vals = ABI_BRIDGE
        .unpack_variable(WRAP_REQUEST_VARIABLE_NAME, value)?
        .into_iter();
    let network_class = vals.next().unwrap().into_u32()?;
    let chain_id = vals.next().unwrap().into_u32()?;
    let to_address = vals.next().unwrap().into_go_string()?;
    let token_standard = vals.next().unwrap().into_token_standard()?;
    let token_address = vals.next().unwrap().into_go_string()?;
    let amount = vals.next().unwrap().into_big_int()?;
    let fee = vals.next().unwrap().into_big_int()?;
    let signature = vals.next().unwrap().into_go_string()?;
    let creation_momentum_height = vals.next().unwrap().into_u64()?;
    let id = Hash::from_bytes(&key[WRAP_TOKEN_REQUEST_ID_OFFSET..])?;
    Ok(WrapTokenRequest {
        network_class,
        chain_id,
        id,
        to_address,
        token_standard,
        token_address,
        amount,
        fee,
        signature,
        creation_momentum_height,
    })
}

pub fn get_wrap_token_request_by_id(
    db: &dyn Db,
    id: Hash,
) -> Result<WrapTokenRequest, DefinitionError> {
    let pair = get_request_pair_by_id(db, id)?;
    let key = get_wrap_token_request_key(pair.creation_momentum_height, pair.id);
    let data = db.get(&key)?;
    parse_wrap_token_request(&key, &data)
}

pub fn get_wrap_token_requests(db: &dyn Db) -> Result<Vec<WrapTokenRequest>, DefinitionError> {
    let mut iterator = db.new_iterator(&WRAP_TOKEN_REQUEST_KEY_PREFIX);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                let msg = err.to_string();
                iterator.release();
                return Err(DefinitionError::Db(DbError::Other(msg)));
            }
            break;
        }
        let key = iterator.key().unwrap_or(&[]);
        let val = iterator.value().unwrap_or(&[]);
        match parse_wrap_token_request(key, val) {
            Ok(info) => list.push(info),
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(list)
}

pub fn scan_wrap_token_requests<F>(db: &dyn Db, visit: F) -> Result<(), DefinitionError>
where
    F: FnMut(&[u8], &[u8]) -> Result<(), DefinitionError>,
{
    scan_entries(
        db,
        &WRAP_TOKEN_REQUEST_KEY_PREFIX,
        check_wrap_token_request_key,
        visit,
    )
}

fn scan_entries<C, F>(
    db: &dyn Db,
    prefix: &[u8],
    check_key: C,
    mut visit: F,
) -> Result<(), DefinitionError>
where
    C: Fn(&[u8]) -> Result<(), DefinitionError>,
    F: FnMut(&[u8], &[u8]) -> Result<(), DefinitionError>,
{
    let mut iterator = db.new_iterator(prefix);
    while iterator.next() {
        let val = iterator.value().unwrap_or(&[]);
        if val.is_empty() {
            iterator.release();
            return Err(VmError::DataNonExistent.into());
        }
        let key = iterator.key().unwrap_or(&[]);
        if let Err(e) = check_key(key) {
            iterator.release();
            return Err(e);
        }
        if let Err(e) = visit(key, val) {
            iterator.release();
            return Err(e);
        }
    }
    let iter_err = iterator.error().map(|e| e.to_string());
    iterator.release();
    if let Some(msg) = iter_err {
        return Err(DefinitionError::Db(DbError::Other(msg)));
    }
    Ok(())
}

// === UnwrapTokenRequest ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnwrapTokenRequest {
    #[serde(rename = "registrationMomentumHeight")]
    pub registration_momentum_height: u64,
    #[serde(rename = "networkClass")]
    pub network_class: u32,
    #[serde(rename = "chainId")]
    pub chain_id: u32,
    #[serde(rename = "transactionHash")]
    pub transaction_hash: Hash,
    #[serde(rename = "logIndex")]
    pub log_index: u32,
    #[serde(rename = "toAddress")]
    pub to_address: Address,
    #[serde(rename = "tokenAddress")]
    pub token_address: GoString,
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
    #[serde(rename = "amount", with = "bigint_string")]
    pub amount: BigInt,
    #[serde(rename = "signature")]
    pub signature: GoString,
    #[serde(rename = "redeemed")]
    pub redeemed: u8,
    #[serde(rename = "revoked")]
    pub revoked: u8,
}

impl UnwrapTokenRequest {
    pub fn key(&self) -> Vec<u8> {
        get_unwrap_token_request_key(self.transaction_hash, self.log_index)
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            UNWRAP_REQUEST_VARIABLE_NAME,
            &[
                self.registration_momentum_height.into(),
                self.network_class.into(),
                self.chain_id.into(),
                self.to_address.into(),
                AbiValue::from(&self.token_address),
                self.token_standard.into(),
                AbiValue::from(&self.amount),
                AbiValue::from(&self.signature),
                self.redeemed.into(),
                self.revoked.into(),
            ],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

/// Key: `[2] || transaction_hash[32] || be_u32(log_index)`.
pub fn get_unwrap_token_request_key(transaction_hash: Hash, log_index: u32) -> Vec<u8> {
    join_bytes(&[
        &UNWRAP_TOKEN_REQUEST_KEY_PREFIX,
        transaction_hash.bytes(),
        &log_index.to_be_bytes(),
    ])
}

fn check_unwrap_token_request_key(key: &[u8]) -> Result<(), DefinitionError> {
    if key.len() < 1 + HASH_SIZE + 4 {
        return Err(DefinitionError::MalformedRequestKey);
    }
    Ok(())
}

pub fn parse_unwrap_token_request(
    key: &[u8],
    value: &[u8],
) -> Result<UnwrapTokenRequest, DefinitionError> {
    if value.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    check_unwrap_token_request_key(key)?;
    let mut vals = ABI_BRIDGE
        .unpack_variable(UNWRAP_REQUEST_VARIABLE_NAME, value)?
        .into_iter();
    let registration_momentum_height = vals.next().unwrap().into_u64()?;
    let network_class = vals.next().unwrap().into_u32()?;
    let chain_id = vals.next().unwrap().into_u32()?;
    let to_address = vals.next().unwrap().into_address()?;
    let token_address = vals.next().unwrap().into_go_string()?;
    let token_standard = vals.next().unwrap().into_token_standard()?;
    let amount = vals.next().unwrap().into_big_int()?;
    let signature = vals.next().unwrap().into_go_string()?;
    let redeemed = vals.next().unwrap().into_u8()?;
    let revoked = vals.next().unwrap().into_u8()?;
    let transaction_hash = Hash::from_bytes(&key[1..1 + HASH_SIZE])?;
    let mut idx_arr = [0u8; 4];
    idx_arr.copy_from_slice(&key[1 + HASH_SIZE..1 + HASH_SIZE + 4]);
    let log_index = u32::from_be_bytes(idx_arr);
    Ok(UnwrapTokenRequest {
        registration_momentum_height,
        network_class,
        chain_id,
        transaction_hash,
        log_index,
        to_address,
        token_address,
        token_standard,
        amount,
        signature,
        redeemed,
        revoked,
    })
}

pub fn get_unwrap_token_request_by_tx_hash_and_log(
    db: &dyn Db,
    tx_hash: Hash,
    log_index: u32,
) -> Result<UnwrapTokenRequest, DefinitionError> {
    let key = get_unwrap_token_request_key(tx_hash, log_index);
    let data = db.get(&key)?;
    parse_unwrap_token_request(&key, &data)
}

pub fn get_unwrap_token_requests(db: &dyn Db) -> Result<Vec<UnwrapTokenRequest>, DefinitionError> {
    let mut iterator = db.new_iterator(&UNWRAP_TOKEN_REQUEST_KEY_PREFIX);
    let mut list = Vec::new();
    loop {
        if !iterator.next() {
            if let Some(err) = iterator.error() {
                let msg = err.to_string();
                iterator.release();
                return Err(DefinitionError::Db(DbError::Other(msg)));
            }
            break;
        }
        let key = iterator.key().unwrap_or(&[]);
        let val = iterator.value().unwrap_or(&[]);
        match parse_unwrap_token_request(key, val) {
            Ok(info) => list.push(info),
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(list)
}

pub fn scan_unwrap_token_requests<F>(db: &dyn Db, visit: F) -> Result<(), DefinitionError>
where
    F: FnMut(&[u8], &[u8]) -> Result<(), DefinitionError>,
{
    scan_entries(
        db,
        &UNWRAP_TOKEN_REQUEST_KEY_PREFIX,
        check_unwrap_token_request_key,
        visit,
    )
}

// === OrchestratorInfo ===

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrchestratorInfoParam {
    pub window_size: u64,
    pub key_gen_threshold: u32,
    pub confirmations_to_finality: u32,
    pub estimated_momentum_time: u32,
}

impl OrchestratorInfoParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(SET_ORCHESTRATOR_INFO_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            window_size: vals.next().unwrap().into_u64()?,
            key_gen_threshold: vals.next().unwrap().into_u32()?,
            confirmations_to_finality: vals.next().unwrap().into_u32()?,
            estimated_momentum_time: vals.next().unwrap().into_u32()?,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestratorInfo {
    #[serde(rename = "windowSize")]
    pub window_size: u64,
    #[serde(rename = "keyGenThreshold")]
    pub key_gen_threshold: u32,
    #[serde(rename = "confirmationsToFinality")]
    pub confirmations_to_finality: u32,
    #[serde(rename = "estimatedMomentumTime")]
    pub estimated_momentum_time: u32,
    #[serde(rename = "allowKeyGenHeight")]
    pub allow_key_gen_height: u64,
}

impl OrchestratorInfo {
    pub fn key(&self) -> Vec<u8> {
        ORCHESTRATOR_INFO_KEY_PREFIX.to_vec()
    }

    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            ORCHESTRATOR_INFO_VARIABLE_NAME,
            &[
                self.window_size.into(),
                self.key_gen_threshold.into(),
                self.confirmations_to_finality.into(),
                self.estimated_momentum_time.into(),
                self.allow_key_gen_height.into(),
            ],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

fn parse_orchestrator_info_variable(data: &[u8]) -> Result<OrchestratorInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_BRIDGE
        .unpack_variable(ORCHESTRATOR_INFO_VARIABLE_NAME, data)?
        .into_iter();
    Ok(OrchestratorInfo {
        window_size: vals.next().unwrap().into_u64()?,
        key_gen_threshold: vals.next().unwrap().into_u32()?,
        confirmations_to_finality: vals.next().unwrap().into_u32()?,
        estimated_momentum_time: vals.next().unwrap().into_u32()?,
        allow_key_gen_height: vals.next().unwrap().into_u64()?,
    })
}

pub fn get_orchestrator_info_variable(db: &dyn Db) -> Result<OrchestratorInfo, DefinitionError> {
    let data = db.get(&ORCHESTRATOR_INFO_KEY_PREFIX)?;
    match parse_orchestrator_info_variable(&data) {
        Err(DefinitionError::Vm(VmError::DataNonExistent)) => Ok(OrchestratorInfo::default()),
        other => other,
    }
}

// === Bridge method parameter structs ===

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrapTokenParam {
    pub network_class: u32,
    pub chain_id: u32,
    pub to_address: GoString,
}

impl WrapTokenParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(WRAP_TOKEN_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            network_class: vals.next().unwrap().into_u32()?,
            chain_id: vals.next().unwrap().into_u32()?,
            to_address: vals.next().unwrap().into_go_string()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateWrapRequestParam {
    pub id: Hash,
    pub signature: GoString,
}

impl UpdateWrapRequestParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(UPDATE_WRAP_REQUEST_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: vals.next().unwrap().into_hash()?,
            signature: vals.next().unwrap().into_go_string()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwrapTokenParam {
    pub network_class: u32,
    pub chain_id: u32,
    pub transaction_hash: Hash,
    pub log_index: u32,
    pub to_address: Address,
    pub token_address: GoString,
    pub amount: BigInt,
    pub signature: GoString,
}

impl UnwrapTokenParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(UNWRAP_TOKEN_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            network_class: vals.next().unwrap().into_u32()?,
            chain_id: vals.next().unwrap().into_u32()?,
            transaction_hash: vals.next().unwrap().into_hash()?,
            log_index: vals.next().unwrap().into_u32()?,
            to_address: vals.next().unwrap().into_address()?,
            token_address: vals.next().unwrap().into_go_string()?,
            amount: vals.next().unwrap().into_big_int()?,
            signature: vals.next().unwrap().into_go_string()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevokeUnwrapParam {
    pub transaction_hash: Hash,
    pub log_index: u32,
}

impl RevokeUnwrapParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(REVOKE_UNWRAP_REQUEST_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            transaction_hash: vals.next().unwrap().into_hash()?,
            log_index: vals.next().unwrap().into_u32()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedeemParam {
    pub transaction_hash: Hash,
    pub log_index: u32,
}

impl RedeemParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(REDEEM_UNWRAP_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            transaction_hash: vals.next().unwrap().into_hash()?,
            log_index: vals.next().unwrap().into_u32()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenPairParam {
    pub network_class: u32,
    pub chain_id: u32,
    pub token_standard: ZenonTokenStandard,
    pub token_address: GoString,
    pub bridgeable: bool,
    pub redeemable: bool,
    pub owned: bool,
    pub min_amount: BigInt,
    pub fee_percentage: u32,
    pub redeem_delay: u32,
    pub metadata: GoString,
}

impl TokenPairParam {
    pub fn unpack_set_token_pair(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(SET_TOKEN_PAIR_METHOD, input)?
            .into_iter();
        Ok(Self {
            network_class: vals.next().unwrap().into_u32()?,
            chain_id: vals.next().unwrap().into_u32()?,
            token_standard: vals.next().unwrap().into_token_standard()?,
            token_address: vals.next().unwrap().into_go_string()?,
            bridgeable: vals.next().unwrap().into_bool()?,
            redeemable: vals.next().unwrap().into_bool()?,
            owned: vals.next().unwrap().into_bool()?,
            min_amount: vals.next().unwrap().into_big_int()?,
            fee_percentage: vals.next().unwrap().into_u32()?,
            redeem_delay: vals.next().unwrap().into_u32()?,
            metadata: vals.next().unwrap().into_go_string()?,
        })
    }

    pub fn unpack_remove_token_pair(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(REMOVE_TOKEN_PAIR_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            network_class: vals.next().unwrap().into_u32()?,
            chain_id: vals.next().unwrap().into_u32()?,
            token_standard: vals.next().unwrap().into_token_standard()?,
            token_address: vals.next().unwrap().into_go_string()?,
            bridgeable: false,
            redeemable: false,
            owned: false,
            min_amount: BigInt::ZERO,
            fee_percentage: 0,
            redeem_delay: 0,
            metadata: GoString::new(),
        })
    }

    /// Returns the SHA3-256 time-challenge parameter digest (`TokenPairParam.Hash`).
    pub fn hash(&self) -> [u8; 32] {
        let nc = uint32_to_bytes(self.network_class);
        let cid = uint32_to_bytes(self.chain_id);
        let addr_lower = go_strings_to_lower(&self.token_address.to_string_lossy());
        let flags = [
            u8::from(self.bridgeable),
            u8::from(self.redeemable),
            u8::from(self.owned),
        ];
        let min_amount = big_int_to_bytes(&self.min_amount);
        let fee = uint32_to_bytes(self.fee_percentage);
        let delay = uint32_to_bytes(self.redeem_delay);
        let meta_hash = crypto::hash_bytes(self.metadata.as_bytes());
        crypto::hash(&[
            &nc,
            &cid,
            self.token_standard.bytes(),
            addr_lower.as_bytes(),
            &flags,
            &min_amount,
            &fee,
            &delay,
            &meta_hash,
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInfoParam {
    pub network_class: u32,
    pub chain_id: u32,
    pub name: GoString,
    pub contract_address: GoString,
    pub metadata: GoString,
}

impl NetworkInfoParam {
    pub fn unpack_set_network(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(SET_NETWORK_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            network_class: vals.next().unwrap().into_u32()?,
            chain_id: vals.next().unwrap().into_u32()?,
            name: vals.next().unwrap().into_go_string()?,
            contract_address: vals.next().unwrap().into_go_string()?,
            metadata: vals.next().unwrap().into_go_string()?,
        })
    }

    pub fn unpack_remove_network(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(REMOVE_NETWORK_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            network_class: vals.next().unwrap().into_u32()?,
            chain_id: vals.next().unwrap().into_u32()?,
            name: GoString::new(),
            contract_address: GoString::new(),
            metadata: GoString::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetNetworkMetadataParam {
    pub network_class: u32,
    pub chain_id: u32,
    pub metadata: GoString,
}

impl SetNetworkMetadataParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(SET_NETWORK_METADATA_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            network_class: vals.next().unwrap().into_u32()?,
            chain_id: vals.next().unwrap().into_u32()?,
            metadata: vals.next().unwrap().into_go_string()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEcdsaPubKeyParam {
    pub pub_key: GoString,
    pub old_pub_key_signature: GoString,
    pub new_pub_key_signature: GoString,
}

impl ChangeEcdsaPubKeyParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            pub_key: vals.next().unwrap().into_go_string()?,
            old_pub_key_signature: vals.next().unwrap().into_go_string()?,
            new_pub_key_signature: vals.next().unwrap().into_go_string()?,
        })
    }
}
