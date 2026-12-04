//! PTLC embedded-contract ABI, method params, storage types, and unlock/reclaim message digests.
//!
//! 1:1 port of Go `vm/embedded/definition/ptlc.go`.

use std::fmt;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::bytes::uint64_to_bytes;
use zenon_common::crypto;
use zenon_common::encoding::base64::encode_base64_std;
use zenon_common::math::I512;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, Hash, ZenonTokenStandard, HASH_SIZE, PTLC_CONTRACT};

use crate::abi::AbiContract;

use super::error::DefinitionError;
use super::macros::{decode_var_values, get_or_empty, i512_to_wire_bytes, key_with_prefix};
use super::serde_helpers::{bigint_string_strict, bytes_base64};

pub const JSON_PTLC: &str = r#"[
	{"type":"function","name":"Create","inputs":[{"name":"expirationTime","type":"int64"},{"name":"pointType","type":"uint8"},{"name":"pointLock","type":"bytes"},{"name":"destination","type":"address"}]},
	{"type":"function","name":"Reclaim","inputs":[{"name":"id","type":"hash"}]},
	{"type":"function","name":"Unlock","inputs":[{"name":"id","type":"hash"},{"name":"signature","type":"bytes"}]},
	{"type":"function","name":"ProxyUnlock","inputs":[{"name":"id","type":"hash"},{"name":"destination","type":"address"},{"name":"signature","type":"bytes"}]},
	{"type":"function","name":"CreateWithReclaimLock","inputs":[{"name":"expirationTime","type":"int64"},{"name":"pointType","type":"uint8"},{"name":"pointLock","type":"bytes"},{"name":"destination","type":"address"},{"name":"reclaimPointType","type":"uint8"},{"name":"reclaimPointLock","type":"bytes"}]},
	{"type":"function","name":"ReclaimWithSignature","inputs":[{"name":"id","type":"hash"},{"name":"signature","type":"bytes"}]},
	{"type":"variable","name":"ptlcInfo","inputs":[{"name":"timeLocked","type":"address"},{"name":"tokenStandard","type":"tokenStandard"},{"name":"amount","type":"uint256"},{"name":"expirationTime","type":"int64"},{"name":"pointType","type":"uint8"},{"name":"pointLock","type":"bytes"},{"name":"destination","type":"address"}]},
	{"type":"variable","name":"ptlcReclaimLock","inputs":[{"name":"pointType","type":"uint8"},{"name":"pointLock","type":"bytes"}]}
]"#;

pub const CREATE_PTLC_METHOD_NAME: &str = "Create";
pub const RECLAIM_PTLC_METHOD_NAME: &str = "Reclaim";
pub const UNLOCK_PTLC_METHOD_NAME: &str = "Unlock";
pub const PROXY_UNLOCK_PTLC_METHOD_NAME: &str = "ProxyUnlock";
pub const CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME: &str = "CreateWithReclaimLock";
pub const RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME: &str = "ReclaimWithSignature";

pub const VARIABLE_NAME_PTLC_INFO: &str = "ptlcInfo";
pub const VARIABLE_NAME_PTLC_RECLAIM_LOCK: &str = "ptlcReclaimLock";

pub const PTLC_UNLOCK_MESSAGE_DOMAIN: &str = "zenon-ptlc-unlock:v1";
pub const PTLC_RECLAIM_MESSAGE_DOMAIN: &str = "zenon-ptlc-reclaim:v1";
pub const PTLC_RECLAIM_SIGNATURE_SIZE: usize = 64;

pub const POINT_TYPE_ED25519: u8 = 0;
pub const POINT_TYPE_BIP340: u8 = 1;
pub const POINT_TYPE_SECP256K1_POINT: u8 = 2;

#[inline]
pub const fn point_type_pub_key_size(point_type: u8) -> Option<u8> {
    match point_type {
        POINT_TYPE_ED25519 | POINT_TYPE_BIP340 => Some(32),
        POINT_TYPE_SECP256K1_POINT => Some(33),
        _ => None,
    }
}

#[inline]
pub const fn point_type_witness_size(point_type: u8) -> Option<u8> {
    match point_type {
        POINT_TYPE_ED25519 | POINT_TYPE_BIP340 => Some(64),
        POINT_TYPE_SECP256K1_POINT => Some(32),
        _ => None,
    }
}

pub static ABI_PTLC: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_PTLC).expect("valid static embedded ABI JSON"));

pub const PTLC_INFO_KEY_PREFIX: [u8; 1] = [1];
pub const PTLC_RECLAIM_LOCK_KEY_PREFIX: [u8; 1] = [2];

abi_params! {
    ABI_PTLC, CREATE_PTLC_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct CreatePtlcParam {
        pub expiration_time: i64,
        pub point_type: u8,
        #[serde(with = "bytes_base64")]
        pub point_lock: Vec<u8>,
        pub destination: Address,
    }
}

abi_params! {
    ABI_PTLC, UNLOCK_PTLC_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UnlockPtlcParam {
        pub id: Hash,
        pub signature: Vec<u8>,
    }
}

abi_params! {
    ABI_PTLC, PROXY_UNLOCK_PTLC_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ProxyUnlockPtlcParam {
        pub id: Hash,
        pub destination: Address,
        pub signature: Vec<u8>,
    }
}

abi_params! {
    ABI_PTLC, CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct CreateWithReclaimLockPtlcParam {
        pub expiration_time: i64,
        pub point_type: u8,
        #[serde(with = "bytes_base64")]
        pub point_lock: Vec<u8>,
        pub destination: Address,
        pub reclaim_point_type: u8,
        #[serde(with = "bytes_base64")]
        pub reclaim_point_lock: Vec<u8>,
    }
}

abi_params! {
    ABI_PTLC, RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ReclaimWithSignaturePtlcParam {
        pub id: Hash,
        pub signature: Vec<u8>,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtlcInfo {
    pub id: Hash,
    pub time_locked: Address,
    pub token_standard: ZenonTokenStandard,
    #[serde(with = "bigint_string_strict")]
    pub amount: I512,
    pub expiration_time: i64,
    pub point_type: u8,
    #[serde(with = "bytes_base64")]
    pub point_lock: Vec<u8>,
    pub destination: Address,
}

impl fmt::Display for PtlcInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Id:{} TimeLocked:{} TokenStandard:{} Amount:{} ExpirationTime:{} PointType:{} PointLock:{} Destination:{} ",
            self.id,
            self.time_locked,
            self.token_standard,
            self.amount,
            self.expiration_time,
            self.point_type,
            encode_base64_std(&self.point_lock),
            self.destination
        )
    }
}

impl PtlcInfo {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PTLC.pack_variable(
            VARIABLE_NAME_PTLC_INFO,
            abi_vals![
                self.time_locked,
                self.token_standard,
                self.amount,
                self.expiration_time,
                self.point_type,
                self.point_lock,
                self.destination
            ],
        )?;
        db.put(&get_ptlc_info_key(self.id), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_ptlc_info_key(self.id))?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtlcReclaimLock {
    pub id: Hash,
    pub point_type: u8,
    #[serde(with = "bytes_base64")]
    pub point_lock: Vec<u8>,
}

impl fmt::Display for PtlcReclaimLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Id:{} PointType:{} PointLock:{} ",
            self.id,
            self.point_type,
            encode_base64_std(&self.point_lock)
        )
    }
}

impl PtlcReclaimLock {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_PTLC.pack_variable(
            VARIABLE_NAME_PTLC_RECLAIM_LOCK,
            abi_vals![self.point_type, self.point_lock],
        )?;
        db.put(&get_ptlc_reclaim_lock_key(self.id), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_ptlc_reclaim_lock_key(self.id))?;
        Ok(())
    }
}

pub fn get_ptlc_reclaim_lock_key(hash: Hash) -> Vec<u8> {
    key_with_prefix(PTLC_RECLAIM_LOCK_KEY_PREFIX[0], &[hash.bytes()])
}

pub fn get_ptlc_reclaim_lock(
    db: &dyn KvRead,
    id: Hash,
) -> Result<PtlcReclaimLock, DefinitionError> {
    let data = get_or_empty(db, &get_ptlc_reclaim_lock_key(id))?;
    let mut vals = decode_var_values(&ABI_PTLC, VARIABLE_NAME_PTLC_RECLAIM_LOCK, &data)?;
    Ok(PtlcReclaimLock {
        id,
        point_type: abi_next!(vals),
        point_lock: abi_next!(vals),
    })
}

/// Returns the 32-byte SHA3-256 message digest a PTLC reclaim signature must sign.
pub fn get_ptlc_reclaim_message(
    chain_identifier: u64,
    reclaim_point_type: u8,
    entry: &PtlcInfo,
) -> [u8; 32] {
    let chain_bytes = uint64_to_bytes(chain_identifier);
    let amount_bytes = i512_to_wire_bytes(entry.amount);
    let exp_bytes = uint64_to_bytes(entry.expiration_time as u64);
    crypto::hash(&[
        PTLC_RECLAIM_MESSAGE_DOMAIN.as_bytes(),
        &chain_bytes,
        PTLC_CONTRACT.bytes(),
        &[reclaim_point_type],
        entry.time_locked.bytes(),
        entry.destination.bytes(),
        entry.token_standard.bytes(),
        &amount_bytes,
        &exp_bytes,
        &[entry.point_type],
        &entry.point_lock,
    ])
}

/// Returns the 32-byte SHA3-256 message digest a PTLC unlock signature must sign.
pub fn get_ptlc_unlock_message(
    chain_identifier: u64,
    point_type: u8,
    id: Hash,
    destination: Address,
) -> [u8; 32] {
    let chain_bytes = uint64_to_bytes(chain_identifier);
    crypto::hash(&[
        PTLC_UNLOCK_MESSAGE_DOMAIN.as_bytes(),
        &chain_bytes,
        PTLC_CONTRACT.bytes(),
        &[point_type],
        id.bytes(),
        destination.bytes(),
    ])
}

pub fn get_ptlc_info_key(hash: Hash) -> Vec<u8> {
    key_with_prefix(PTLC_INFO_KEY_PREFIX[0], &[hash.bytes()])
}

pub fn is_ptlc_info_key(key: &[u8]) -> bool {
    key.len() == 1 + HASH_SIZE && key[0] == PTLC_INFO_KEY_PREFIX[0]
}

pub fn unmarshal_ptlc_info_key(key: &[u8]) -> Result<Hash, DefinitionError> {
    if !is_ptlc_info_key(key) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not ptlc info key".to_owned(),
        ));
    }
    Ok(Hash::from_bytes(&key[1..])?)
}

fn parse_ptlc_info(key: &[u8], data: &[u8]) -> Result<PtlcInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_PTLC, VARIABLE_NAME_PTLC_INFO, data)?;
    let time_locked = abi_next!(vals);
    let token_standard = abi_next!(vals);
    let amount = abi_next!(vals);
    let expiration_time = abi_next!(vals);
    let point_type = abi_next!(vals);
    let point_lock = abi_next!(vals);
    let destination = abi_next!(vals);
    let id = unmarshal_ptlc_info_key(key)?;
    Ok(PtlcInfo {
        id,
        time_locked,
        token_standard,
        amount,
        expiration_time,
        point_type,
        point_lock,
        destination,
    })
}

pub fn get_ptlc_info(db: &dyn KvRead, id: Hash) -> Result<PtlcInfo, DefinitionError> {
    let key = get_ptlc_info_key(id);
    parse_ptlc_info(&key, &get_or_empty(db, &key)?)
}
