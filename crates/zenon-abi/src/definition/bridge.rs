//! Bridge embedded-contract ABI, method params, network/token-pair/wrap/unwrap storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/bridge.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::bytes::uint32_to_bytes;
use zenon_common::crypto;
use zenon_common::math::I512;
use zenon_common::params::ProtocolParams;
use zenon_common::storage::{KvError, KvRead, KvWrite};
use zenon_common::types::{Address, Hash, ZenonTokenStandard, ADDRESS_SIZE, HASH_SIZE};

use crate::abi::{
    go_strings_to_lower, length_prefix_points_to, AbiContract, AbiType, GoString, WORD_SIZE,
};
use crate::constants::{VmError, INITIAL_BRIDGE_ADMINISTRATOR, MIN_UNHALT_DURATION_IN_MOMENTUMS};

use super::error::DefinitionError;
use super::macros::{
    collect_strict, decode_var_values, get_or_empty, i512_to_wire_bytes, key_with_prefix,
    or_default_if_nonexistent,
};
use super::serde_helpers::bigint_string;

pub const JSON_BRIDGE: &str = r#"[
	{"type":"function","name":"WrapToken","inputs":[{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"},{"name":"toAddress","type":"string"}]},
	{"type":"function","name":"UpdateWrapRequest","inputs":[{"name":"id","type":"hash"},{"name":"signature","type":"string"}]},
	{"type":"function","name":"SetNetwork","inputs":[{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"},{"name":"name","type":"string"},{"name":"contractAddress","type":"string"},{"name":"metadata","type":"string"}]},
	{"type":"function","name":"RemoveNetwork","inputs":[{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"}]},
	{"type":"function","name":"SetTokenPair","inputs":[{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"},{"name":"tokenStandard","type":"tokenStandard"},{"name":"tokenAddress","type":"string"},{"name":"bridgeable","type":"bool"},{"name":"redeemable","type":"bool"},{"name":"owned","type":"bool"},{"name":"minAmount","type":"uint256"},{"name":"feePercentage","type":"uint32"},{"name":"redeemDelay","type":"uint32"},{"name":"metadata","type":"string"}]},
	{"type":"function","name":"SetNetworkMetadata","inputs":[{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"},{"name":"metadata","type":"string"}]},
	{"type":"function","name":"RemoveTokenPair","inputs":[{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"},{"name":"tokenStandard","type":"tokenStandard"},{"name":"tokenAddress","type":"string"}]},
	{"type":"function","name":"Halt","inputs":[{"name":"signature","type":"string"}]},
	{"type":"function","name":"Unhalt","inputs":[]},
	{"type":"function","name":"Emergency","inputs":[]},
	{"type":"function","name":"ChangeTssECDSAPubKey","inputs":[{"name":"pubKey","type":"string"},{"name":"oldPubKeySignature","type":"string"},{"name":"newPubKeySignature","type":"string"}]},
	{"type":"function","name":"ChangeAdministrator","inputs":[{"name":"administrator","type":"address"}]},
	{"type":"function","name":"ProposeAdministrator","inputs":[{"name":"address","type":"address"}]},
	{"type":"function","name":"SetAllowKeyGen","inputs":[{"name":"allowKeyGen","type":"bool"}]},
	{"type":"function","name":"SetRedeemDelay","inputs":[{"name":"redeemDelay","type":"uint64"}]},
	{"type":"function","name":"SetBridgeMetadata","inputs":[{"name":"metadata","type":"string"}]},
	{"type":"function","name":"UnwrapToken","inputs":[{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"},{"name":"transactionHash","type":"hash"},{"name":"logIndex","type":"uint32"},{"name":"toAddress","type":"address"},{"name":"tokenAddress","type":"string"},{"name":"amount","type":"uint256"},{"name":"signature","type":"string"}]},
	{"type":"function","name":"RevokeUnwrapRequest","inputs":[{"name":"transactionHash","type":"hash"},{"name":"logIndex","type":"uint32"}]},
	{"type":"function","name":"Redeem","inputs":[{"name":"transactionHash","type":"hash"},{"name":"logIndex","type":"uint32"}]},
	{"type":"function","name":"NominateGuardians","inputs":[{"name":"guardians","type":"address[]"}]},
	{"type":"function","name":"SetOrchestratorInfo","inputs":[{"name":"windowSize","type":"uint64"},{"name":"keyGenThreshold","type":"uint32"},{"name":"confirmationsToFinality","type":"uint32"},{"name":"estimatedMomentumTime","type":"uint32"}]},
	{"type":"variable","name":"wrapRequest","inputs":[{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"},{"name":"toAddress","type":"string"},{"name":"tokenStandard","type":"tokenStandard"},{"name":"tokenAddress","type":"string"},{"name":"amount","type":"uint256"},{"name":"fee","type":"uint256"},{"name":"signature","type":"string"},{"name":"creationMomentumHeight","type":"uint64"}]},
	{"type":"variable","name":"requestPair","inputs":[{"name":"creationMomentumHeight","type":"uint64"}]},
	{"type":"variable","name":"unwrapRequest","inputs":[{"name":"registrationMomentumHeight","type":"uint64"},{"name":"networkClass","type":"uint32"},{"name":"chainId","type":"uint32"},{"name":"toAddress","type":"address"},{"name":"tokenAddress","type":"string"},{"name":"tokenStandard","type":"tokenStandard"},{"name":"amount","type":"uint256"},{"name":"signature","type":"string"},{"name":"redeemed","type":"uint8"},{"name":"revoked","type":"uint8"}]},
	{"type":"variable","name":"bridgeInfo","inputs":[{"name":"administrator","type":"address"},{"name":"compressedTssECDSAPubKey","type":"string"},{"name":"decompressedTssECDSAPubKey","type":"string"},{"name":"allowKeyGen","type":"bool"},{"name":"halted","type":"bool"},{"name":"unhaltedAt","type":"uint64"},{"name":"unhaltDurationInMomentums","type":"uint64"},{"name":"tssNonce","type":"uint64"},{"name":"metadata","type":"string"}]},
	{"type":"variable","name":"orchestratorInfo","inputs":[{"name":"windowSize","type":"uint64"},{"name":"keyGenThreshold","type":"uint32"},{"name":"confirmationsToFinality","type":"uint32"},{"name":"estimatedMomentumTime","type":"uint32"},{"name":"allowKeyGenHeight","type":"uint64"}]},
	{"type":"variable","name":"networkInfo","inputs":[{"name":"networkClass","type":"uint32"},{"name":"id","type":"uint32"},{"name":"name","type":"string"},{"name":"contractAddress","type":"string"},{"name":"metadata","type":"string"},{"name":"tokenPairs","type":"bytes[]"}]},
	{"type":"variable","name":"tokenPair","inputs":[{"name":"tokenStandard","type":"tokenStandard"},{"name":"tokenAddress","type":"string"},{"name":"bridgeable","type":"bool"},{"name":"redeemable","type":"bool"},{"name":"owned","type":"bool"},{"name":"minAmount","type":"uint256"},{"name":"feePercentage","type":"uint32"},{"name":"redeemDelay","type":"uint32"},{"name":"metadata","type":"string"}]},
	{"type":"variable","name":"feeTokenPair","inputs":[{"name":"accumulatedFee","type":"uint256"}]}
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

pub static ABI_BRIDGE: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_BRIDGE).expect("valid static embedded ABI JSON"));

pub const WRAP_TOKEN_REQUEST_KEY_PREFIX: [u8; 1] = [1];
pub const UNWRAP_TOKEN_REQUEST_KEY_PREFIX: [u8; 1] = [2];
pub const BRIDGE_INFO_KEY_PREFIX: [u8; 1] = [3];
pub const ORCHESTRATOR_INFO_KEY_PREFIX: [u8; 1] = [4];
pub const NETWORK_INFO_KEY_PREFIX: [u8; 1] = [5];
pub const REQUEST_PAIR_KEY_PREFIX: [u8; 1] = [6];
pub const FEE_TOKEN_PAIR_KEY_PREFIX: [u8; 1] = [7];

pub const NOM_CLASS: u32 = 1;
pub const EVM_CLASS: u32 = 2;

pub static UINT256_TY: LazyLock<AbiType> =
    LazyLock::new(|| AbiType::new("uint256").expect("valid uint256"));
pub static ADDRESS_TY: LazyLock<AbiType> =
    LazyLock::new(|| AbiType::new("address").expect("valid address"));
pub static STRING_TY: LazyLock<AbiType> =
    LazyLock::new(|| AbiType::new("string").expect("valid string"));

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
    fn default_with(administrator: Address, unhalt_duration_in_momentums: u64) -> Self {
        Self {
            administrator,
            compressed_tss_ecdsa_pub_key: GoString::new(),
            decompressed_tss_ecdsa_pub_key: GoString::new(),
            allow_key_gen: false,
            halted: false,
            unhalted_at: 0,
            unhalt_duration_in_momentums,
            tss_nonce: 0,
            metadata: GoString::from("{}"),
        }
    }

    pub fn defaults() -> Self {
        Self::default_with(
            INITIAL_BRIDGE_ADMINISTRATOR,
            MIN_UNHALT_DURATION_IN_MOMENTUMS,
        )
    }

    pub fn defaults_from_params(params: &ProtocolParams) -> Self {
        Self::default_with(
            params.initial_bridge_administrator,
            params.min_unhalt_duration_in_momentums,
        )
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            BRIDGE_INFO_VARIABLE_NAME,
            abi_vals![
                self.administrator,
                self.compressed_tss_ecdsa_pub_key,
                self.decompressed_tss_ecdsa_pub_key,
                self.allow_key_gen,
                self.halted,
                self.unhalted_at,
                self.unhalt_duration_in_momentums,
                self.tss_nonce,
                self.metadata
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
    let mut vals = decode_var_values(&ABI_BRIDGE, BRIDGE_INFO_VARIABLE_NAME, data)?;
    Ok(BridgeInfoVariable {
        administrator: abi_next!(vals),
        compressed_tss_ecdsa_pub_key: abi_next!(vals),
        decompressed_tss_ecdsa_pub_key: abi_next!(vals),
        allow_key_gen: abi_next!(vals),
        halted: abi_next!(vals),
        unhalted_at: abi_next!(vals),
        unhalt_duration_in_momentums: abi_next!(vals),
        tss_nonce: abi_next!(vals),
        metadata: abi_next!(vals),
    })
}

pub fn get_bridge_info_variable(db: &dyn KvRead) -> Result<BridgeInfoVariable, DefinitionError> {
    parse_bridge_info_variable(
        &get_or_empty(db, &BRIDGE_INFO_KEY_PREFIX)?,
        BridgeInfoVariable::defaults(),
    )
}

pub fn get_bridge_info_variable_with_params(
    db: &dyn KvRead,
    params: &ProtocolParams,
) -> Result<BridgeInfoVariable, DefinitionError> {
    parse_bridge_info_variable(
        &get_or_empty(db, &BRIDGE_INFO_KEY_PREFIX)?,
        BridgeInfoVariable::defaults_from_params(params),
    )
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

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            NETWORK_INFO_VARIABLE_NAME,
            abi_vals![
                self.network_class,
                self.id,
                self.name,
                self.contract_address,
                self.metadata,
                self.token_pairs
            ],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenPair {
    pub token_standard: ZenonTokenStandard,
    pub token_address: GoString,
    pub bridgeable: bool,
    pub redeemable: bool,
    pub owned: bool,
    #[serde(with = "bigint_string")]
    pub min_amount: I512,
    pub fee_percentage: u32,
    pub redeem_delay: u32,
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
    #[serde(rename = "tokenPairs")]
    pub token_pairs: Option<Vec<TokenPair>>,
}

impl NetworkInfo {
    /// What stands for a network that is not stored.
    pub fn missing() -> Self {
        Self {
            network_class: 0,
            id: 0,
            name: GoString::new(),
            contract_address: GoString::new(),
            metadata: GoString::from("{}"),
            token_pairs: None,
        }
    }

    #[inline]
    pub fn token_pairs_slice(&self) -> &[TokenPair] {
        self.token_pairs.as_deref().unwrap_or(&[])
    }
}

/// Key: `[5] || be_u32(network_class) || be_u32(chain_id)`.
pub fn get_network_info_key(network_class: u32, chain_id: u32) -> Vec<u8> {
    key_with_prefix(
        NETWORK_INFO_KEY_PREFIX[0],
        &[&network_class.to_be_bytes(), &chain_id.to_be_bytes()],
    )
}

fn parse_token_pair(raw: &[u8]) -> Result<TokenPair, DefinitionError> {
    let mut it = ABI_BRIDGE
        .unpack_variable(TOKEN_PAIR_VARIABLE_NAME, raw)?
        .into_iter();
    Ok(TokenPair {
        token_standard: abi_next!(it),
        token_address: abi_next!(it),
        bridgeable: abi_next!(it),
        redeemable: abi_next!(it),
        owned: abi_next!(it),
        min_amount: abi_next!(it),
        fee_percentage: abi_next!(it),
        redeem_delay: abi_next!(it),
        metadata: abi_next!(it),
    })
}

pub(super) fn parse_network_info_variable(data: &[u8]) -> Result<NetworkInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_BRIDGE, NETWORK_INFO_VARIABLE_NAME, data)?;
    let network_class = abi_next!(vals);
    let id = abi_next!(vals);
    let name = abi_next!(vals);
    let contract_address = abi_next!(vals);
    let metadata = abi_next!(vals);
    let raw_pairs: Vec<Vec<u8>> = abi_next!(vals);
    let token_pairs = raw_pairs
        .iter()
        .map(|raw| parse_token_pair(raw))
        .collect::<Result<_, _>>()?;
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
        token_pairs.push(ABI_BRIDGE.pack_variable(
            TOKEN_PAIR_VARIABLE_NAME,
            abi_vals![
                pair.token_standard,
                pair.token_address,
                pair.bridgeable,
                pair.redeemable,
                pair.owned,
                pair.min_amount,
                pair.fee_percentage,
                pair.redeem_delay,
                pair.metadata
            ],
        )?);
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
    db: &dyn KvRead,
    network_class: u32,
    chain_id: u32,
) -> Result<NetworkInfo, DefinitionError> {
    let data = get_or_empty(db, &get_network_info_key(network_class, chain_id))?;
    or_default_if_nonexistent(parse_network_info_variable(&data), NetworkInfo::missing)
}

/// Returns the token pair of `zts` on `(network_class, chain_id)`, or `KvError::NotFound`.
pub fn get_token_pair_variable(
    db: &dyn KvRead,
    network_class: u32,
    chain_id: u32,
    zts: ZenonTokenStandard,
) -> Result<TokenPair, DefinitionError> {
    let network_info = get_network_info_variable(db, network_class, chain_id)?;
    network_info
        .token_pairs
        .into_iter()
        .flatten()
        .find(|p| p.token_standard == zts)
        .ok_or(DefinitionError::Kv(KvError::NotFound))
}

// === ZtsFeesInfo ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZtsFeesInfo {
    pub token_standard: ZenonTokenStandard,
    #[serde(with = "bigint_string")]
    pub accumulated_fee: I512,
}

impl ZtsFeesInfo {
    pub fn key(&self) -> Vec<u8> {
        key_with_prefix(FEE_TOKEN_PAIR_KEY_PREFIX[0], &[self.token_standard.bytes()])
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            FEE_TOKEN_PAIR_VARIABLE_NAME,
            abi_vals![self.accumulated_fee],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

fn parse_zts_fees_info_variable(key: &[u8], data: &[u8]) -> Result<ZtsFeesInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_BRIDGE, FEE_TOKEN_PAIR_VARIABLE_NAME, data)?;
    let accumulated_fee = abi_next!(vals);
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
    db: &dyn KvRead,
    token_standard: ZenonTokenStandard,
) -> Result<ZtsFeesInfo, DefinitionError> {
    let key = key_with_prefix(FEE_TOKEN_PAIR_KEY_PREFIX[0], &[token_standard.bytes()]);
    let data = get_or_empty(db, &key)?;
    or_default_if_nonexistent(parse_zts_fees_info_variable(&key, &data), || ZtsFeesInfo {
        token_standard,
        accumulated_fee: I512::ZERO,
    })
}

// === RequestPair ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPair {
    pub id: Hash,
    pub creation_momentum_height: u64,
}

impl RequestPair {
    pub fn key(&self) -> Vec<u8> {
        get_request_pair_key(self.id)
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            REQUEST_PAIR_VARIABLE_NAME,
            abi_vals![self.creation_momentum_height],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }
}

pub fn get_request_pair_key(id: Hash) -> Vec<u8> {
    key_with_prefix(REQUEST_PAIR_KEY_PREFIX[0], &[id.bytes()])
}

pub fn get_request_pair_by_id(db: &dyn KvRead, id: Hash) -> Result<RequestPair, DefinitionError> {
    let key = get_request_pair_key(id);
    let data = get_or_empty(db, &key)?;
    let mut vals = decode_var_values(&ABI_BRIDGE, REQUEST_PAIR_VARIABLE_NAME, &data)?;
    let creation_momentum_height = abi_next!(vals);
    let id = Hash::from_bytes(key.get(1..).unwrap_or(&[]))?;
    Ok(RequestPair {
        id,
        creation_momentum_height,
    })
}

// === WrapTokenRequest ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrapTokenRequest {
    pub network_class: u32,
    pub chain_id: u32,
    pub id: Hash,
    pub to_address: GoString,
    pub token_standard: ZenonTokenStandard,
    pub token_address: GoString,
    #[serde(with = "bigint_string")]
    pub amount: I512,
    #[serde(with = "bigint_string")]
    pub fee: I512,
    pub signature: GoString,
    pub creation_momentum_height: u64,
}

impl WrapTokenRequest {
    pub fn key(&self) -> Vec<u8> {
        get_wrap_token_request_key(self.creation_momentum_height, self.id)
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            WRAP_REQUEST_VARIABLE_NAME,
            abi_vals![
                self.network_class,
                self.chain_id,
                self.to_address,
                self.token_standard,
                self.token_address,
                self.amount,
                self.fee,
                self.signature,
                self.creation_momentum_height
            ],
        )?;
        let pair = ABI_BRIDGE.pack_variable(
            REQUEST_PAIR_VARIABLE_NAME,
            abi_vals![self.creation_momentum_height],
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
    key_with_prefix(
        WRAP_TOKEN_REQUEST_KEY_PREFIX[0],
        &[height_str.as_bytes(), id.bytes()],
    )
}

/// The request id is the end of the key: the decimal height in front of it has no fixed width.
fn wrap_token_request_id(key: &[u8]) -> Option<&[u8]> {
    (key.len() > HASH_SIZE).then(|| &key[key.len() - HASH_SIZE..])
}

pub fn parse_wrap_token_request(
    key: &[u8],
    value: &[u8],
) -> Result<WrapTokenRequest, DefinitionError> {
    if value.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let id = wrap_token_request_id(key).ok_or(DefinitionError::MalformedRequestKey)?;
    let mut vals = decode_var_values(&ABI_BRIDGE, WRAP_REQUEST_VARIABLE_NAME, value)?;
    Ok(WrapTokenRequest {
        network_class: abi_next!(vals),
        chain_id: abi_next!(vals),
        to_address: abi_next!(vals),
        token_standard: abi_next!(vals),
        token_address: abi_next!(vals),
        amount: abi_next!(vals),
        fee: abi_next!(vals),
        signature: abi_next!(vals),
        creation_momentum_height: abi_next!(vals),
        id: Hash::from_bytes(id)?,
    })
}

/// What a list of wrap requests is sorted and filtered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapTokenRequestHead {
    pub id: Hash,
    pub creation_momentum_height: u64,
    pub is_signed: bool,
}

/// Reads the head of a wrap request without decoding the rest. `None` if there is none; decoding
/// then tells why.
pub fn peek_wrap_token_request(key: &[u8], value: &[u8]) -> Option<WrapTokenRequestHead> {
    let (words, _) = value.as_chunks::<WORD_SIZE>();
    let [_, _, _, _, _, _, _, _, height, ..] = words else {
        return None;
    };
    let (_, signature_len) = length_prefix_points_to(7 * WORD_SIZE, value).ok()?;
    Some(WrapTokenRequestHead {
        id: Hash::from_bytes(wrap_token_request_id(key)?).ok()?,
        creation_momentum_height: low_u64(height),
        is_signed: signature_len > 0,
    })
}

/// A `uint64` as the ABI decoder reads it, whatever is in the rest of the word.
fn low_u64(word: &[u8; WORD_SIZE]) -> u64 {
    let (_, low) = word.split_last_chunk().expect("a word has 32 bytes");
    u64::from_be_bytes(*low)
}

pub fn get_wrap_token_request_by_id(
    db: &dyn KvRead,
    id: Hash,
) -> Result<WrapTokenRequest, DefinitionError> {
    let pair = get_request_pair_by_id(db, id)?;
    let key = get_wrap_token_request_key(pair.creation_momentum_height, pair.id);
    parse_wrap_token_request(&key, &get_or_empty(db, &key)?)
}

pub fn get_wrap_token_requests(db: &dyn KvRead) -> Result<Vec<WrapTokenRequest>, DefinitionError> {
    collect_strict(db, &WRAP_TOKEN_REQUEST_KEY_PREFIX, parse_wrap_token_request)
}

/// Walks the wrap requests in key order, newest height first. A key too short to hold an id is
/// no request; an empty value fails the walk. `check` is called first and again before anything is
/// made of an entry; its error ends the walk.
pub fn scan_wrap_token_requests<E, C, F>(
    db: &dyn KvRead,
    mut check: C,
    mut visit: F,
) -> Result<(), E>
where
    E: From<DefinitionError>,
    C: FnMut() -> Result<(), E>,
    F: FnMut(&[u8], &[u8]) -> Result<(), E>,
{
    check()?;
    for item in db
        .iter_prefix(&WRAP_TOKEN_REQUEST_KEY_PREFIX)
        .map_err(DefinitionError::from)?
    {
        check()?;
        let (key, value) = item.map_err(DefinitionError::from)?;
        if wrap_token_request_id(&key).is_none() {
            continue;
        }
        if value.is_empty() {
            return Err(DefinitionError::from(VmError::DataNonExistent).into());
        }
        visit(&key, &value)?;
    }
    Ok(())
}

// === UnwrapTokenRequest ===

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnwrapTokenRequest {
    pub registration_momentum_height: u64,
    pub network_class: u32,
    pub chain_id: u32,
    pub transaction_hash: Hash,
    pub log_index: u32,
    pub to_address: Address,
    pub token_address: GoString,
    pub token_standard: ZenonTokenStandard,
    #[serde(with = "bigint_string")]
    pub amount: I512,
    pub signature: GoString,
    pub redeemed: u8,
    pub revoked: u8,
}

impl UnwrapTokenRequest {
    pub fn key(&self) -> Vec<u8> {
        get_unwrap_token_request_key(self.transaction_hash, self.log_index)
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            UNWRAP_REQUEST_VARIABLE_NAME,
            abi_vals![
                self.registration_momentum_height,
                self.network_class,
                self.chain_id,
                self.to_address,
                self.token_address,
                self.token_standard,
                self.amount,
                self.signature,
                self.redeemed,
                self.revoked
            ],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

/// Key: `[2] || transaction_hash[32] || be_u32(log_index)`.
pub fn get_unwrap_token_request_key(transaction_hash: Hash, log_index: u32) -> Vec<u8> {
    key_with_prefix(
        UNWRAP_TOKEN_REQUEST_KEY_PREFIX[0],
        &[transaction_hash.bytes(), &log_index.to_be_bytes()],
    )
}

/// The transaction hash and the log index in a key. What follows them does not matter.
fn unwrap_token_request_id(key: &[u8]) -> Result<(Hash, u32), DefinitionError> {
    let id = key.get(1..).and_then(<[u8]>::split_first_chunk);
    let Some((hash, [a, b, c, d, ..])) = id else {
        return Err(DefinitionError::MalformedRequestKey);
    };
    let hash: &[u8; HASH_SIZE] = hash;
    Ok((
        Hash::from_bytes(hash)?,
        u32::from_be_bytes([*a, *b, *c, *d]),
    ))
}

pub fn parse_unwrap_token_request(
    key: &[u8],
    value: &[u8],
) -> Result<UnwrapTokenRequest, DefinitionError> {
    if value.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let (transaction_hash, log_index) = unwrap_token_request_id(key)?;
    let mut vals = decode_var_values(&ABI_BRIDGE, UNWRAP_REQUEST_VARIABLE_NAME, value)?;
    let registration_momentum_height = abi_next!(vals);
    let network_class = abi_next!(vals);
    let chain_id = abi_next!(vals);
    let to_address = abi_next!(vals);
    let token_address = abi_next!(vals);
    let token_standard = abi_next!(vals);
    let amount = abi_next!(vals);
    let signature = abi_next!(vals);
    let redeemed = abi_next!(vals);
    let revoked = abi_next!(vals);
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

/// What a list of unwrap requests is sorted and filtered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnwrapTokenRequestHead<'a> {
    pub registration_momentum_height: u64,
    pub transaction_hash: Hash,
    pub log_index: u32,
    pub network_class: u32,
    pub chain_id: u32,
    pub to_address: Address,
    pub token_address: &'a [u8],
}

/// Reads the head of an unwrap request without decoding the rest, as [`peek_wrap_token_request`]
/// does.
pub fn peek_unwrap_token_request<'a>(
    key: &[u8],
    value: &'a [u8],
) -> Option<UnwrapTokenRequestHead<'a>> {
    let (words, _) = value.as_chunks::<WORD_SIZE>();
    let [height, class, chain, to_address, _, _, _, _, _, _, ..] = words else {
        return None;
    };
    let (at, len) = length_prefix_points_to(4 * WORD_SIZE, value).ok()?;
    let (transaction_hash, log_index) = unwrap_token_request_id(key).ok()?;
    Some(UnwrapTokenRequestHead {
        registration_momentum_height: low_u64(height),
        transaction_hash,
        log_index,
        network_class: low_u64(class) as u32,
        chain_id: low_u64(chain) as u32,
        to_address: Address::from_bytes(&to_address[WORD_SIZE - ADDRESS_SIZE..]).ok()?,
        token_address: &value[at..at + len],
    })
}

pub fn get_unwrap_token_request_by_tx_hash_and_log(
    db: &dyn KvRead,
    tx_hash: Hash,
    log_index: u32,
) -> Result<UnwrapTokenRequest, DefinitionError> {
    let key = get_unwrap_token_request_key(tx_hash, log_index);
    parse_unwrap_token_request(&key, &get_or_empty(db, &key)?)
}

pub fn get_unwrap_token_requests(
    db: &dyn KvRead,
) -> Result<Vec<UnwrapTokenRequest>, DefinitionError> {
    collect_strict(
        db,
        &UNWRAP_TOKEN_REQUEST_KEY_PREFIX,
        parse_unwrap_token_request,
    )
}

/// Walks the unwrap requests in key order, by transaction hash and log index. Keys too short to
/// hold both and empty values are skipped. `check` is called as in [`scan_wrap_token_requests`].
pub fn scan_unwrap_token_requests<E, C, F>(
    db: &dyn KvRead,
    mut check: C,
    mut visit: F,
) -> Result<(), E>
where
    E: From<DefinitionError>,
    C: FnMut() -> Result<(), E>,
    F: FnMut(&[u8], &[u8]) -> Result<(), E>,
{
    check()?;
    for item in db
        .iter_prefix(&UNWRAP_TOKEN_REQUEST_KEY_PREFIX)
        .map_err(DefinitionError::from)?
    {
        check()?;
        let (key, value) = item.map_err(DefinitionError::from)?;
        if unwrap_token_request_id(&key).is_ok() && !value.is_empty() {
            visit(&key, &value)?;
        }
    }
    Ok(())
}

// === OrchestratorInfo ===

abi_unpack_params! {
    ABI_BRIDGE, SET_ORCHESTRATOR_INFO_METHOD_NAME,
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct OrchestratorInfoParam {
        pub window_size: u64,
        pub key_gen_threshold: u32,
        pub confirmations_to_finality: u32,
        pub estimated_momentum_time: u32,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestratorInfo {
    pub window_size: u64,
    pub key_gen_threshold: u32,
    pub confirmations_to_finality: u32,
    pub estimated_momentum_time: u32,
    pub allow_key_gen_height: u64,
}

impl OrchestratorInfo {
    pub fn key(&self) -> Vec<u8> {
        ORCHESTRATOR_INFO_KEY_PREFIX.to_vec()
    }

    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_BRIDGE.pack_variable(
            ORCHESTRATOR_INFO_VARIABLE_NAME,
            abi_vals![
                self.window_size,
                self.key_gen_threshold,
                self.confirmations_to_finality,
                self.estimated_momentum_time,
                self.allow_key_gen_height
            ],
        )?;
        db.put(&self.key(), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&self.key())?;
        Ok(())
    }
}

pub fn get_orchestrator_info_variable(
    db: &dyn KvRead,
) -> Result<OrchestratorInfo, DefinitionError> {
    let data = get_or_empty(db, &ORCHESTRATOR_INFO_KEY_PREFIX)?;
    or_default_if_nonexistent(
        decode_var_values(&ABI_BRIDGE, ORCHESTRATOR_INFO_VARIABLE_NAME, &data).and_then(
            |mut vals| {
                Ok(OrchestratorInfo {
                    window_size: abi_next!(vals),
                    key_gen_threshold: abi_next!(vals),
                    confirmations_to_finality: abi_next!(vals),
                    estimated_momentum_time: abi_next!(vals),
                    allow_key_gen_height: abi_next!(vals),
                })
            },
        ),
        OrchestratorInfo::default,
    )
}

// === Bridge method parameter structs ===

abi_unpack_params! {
    ABI_BRIDGE, WRAP_TOKEN_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct WrapTokenParam {
        pub network_class: u32,
        pub chain_id: u32,
        pub to_address: GoString,
    }
}

abi_unpack_params! {
    ABI_BRIDGE, UPDATE_WRAP_REQUEST_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UpdateWrapRequestParam {
        pub id: Hash,
        pub signature: GoString,
    }
}

abi_unpack_params! {
    ABI_BRIDGE, UNWRAP_TOKEN_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UnwrapTokenParam {
        pub network_class: u32,
        pub chain_id: u32,
        pub transaction_hash: Hash,
        pub log_index: u32,
        pub to_address: Address,
        pub token_address: GoString,
        pub amount: I512,
        pub signature: GoString,
    }
}

abi_unpack_params! {
    ABI_BRIDGE, REVOKE_UNWRAP_REQUEST_METHOD_NAME,
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RevokeUnwrapParam {
        pub transaction_hash: Hash,
        pub log_index: u32,
    }
}

abi_unpack_params! {
    ABI_BRIDGE, REDEEM_UNWRAP_METHOD_NAME,
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RedeemParam {
        pub transaction_hash: Hash,
        pub log_index: u32,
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
    pub min_amount: I512,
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
            network_class: abi_next!(vals),
            chain_id: abi_next!(vals),
            token_standard: abi_next!(vals),
            token_address: abi_next!(vals),
            bridgeable: abi_next!(vals),
            redeemable: abi_next!(vals),
            owned: abi_next!(vals),
            min_amount: abi_next!(vals),
            fee_percentage: abi_next!(vals),
            redeem_delay: abi_next!(vals),
            metadata: abi_next!(vals),
        })
    }

    pub fn unpack_remove_token_pair(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(REMOVE_TOKEN_PAIR_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            network_class: abi_next!(vals),
            chain_id: abi_next!(vals),
            token_standard: abi_next!(vals),
            token_address: abi_next!(vals),
            bridgeable: false,
            redeemable: false,
            owned: false,
            min_amount: I512::ZERO,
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
        let min_amount = i512_to_wire_bytes(self.min_amount);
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
            network_class: abi_next!(vals),
            chain_id: abi_next!(vals),
            name: abi_next!(vals),
            contract_address: abi_next!(vals),
            metadata: abi_next!(vals),
        })
    }

    pub fn unpack_remove_network(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_BRIDGE
            .unpack_method(REMOVE_NETWORK_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            network_class: abi_next!(vals),
            chain_id: abi_next!(vals),
            name: GoString::new(),
            contract_address: GoString::new(),
            metadata: GoString::new(),
        })
    }
}

abi_unpack_params! {
    ABI_BRIDGE, SET_NETWORK_METADATA_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SetNetworkMetadataParam {
        pub network_class: u32,
        pub chain_id: u32,
        pub metadata: GoString,
    }
}

abi_unpack_params! {
    ABI_BRIDGE, CHANGE_TSS_ECDSA_PUB_KEY_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ChangeEcdsaPubKeyParam {
        pub pub_key: GoString,
        pub old_pub_key_signature: GoString,
        pub new_pub_key_signature: GoString,
    }
}
