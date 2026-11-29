//! PTLC embedded-contract ABI, method params, storage types, and unlock/reclaim message digests.
//!
//! 1:1 port of Go `vm/embedded/definition/ptlc.go`.

use std::fmt;
use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::{big_int_to_bytes, join_bytes, uint64_to_bytes};
use zenon_common::crypto::{self, encode_base64_std};
use zenon_common::db::Db;
use zenon_common::types::{Address, Hash, ZenonTokenStandard, HASH_SIZE, PTLC_CONTRACT};

use crate::abi::{AbiContract, AbiValue};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::serde_helpers::{bigint_string_strict, bytes_base64};

pub const JSON_PTLC: &str = r#"
	[
		{"type":"function","name":"Create", "inputs":[
			{"name":"expirationTime","type":"int64"},
			{"name":"pointType","type":"uint8"},
			{"name":"pointLock","type":"bytes"},
			{"name":"destination","type":"address"}
		]},
		{"type":"function","name":"Reclaim","inputs":[
			{"name":"id","type":"hash"}
		]},
		{"type":"function","name":"Unlock","inputs":[
			{"name":"id","type":"hash"},
			{"name":"signature","type":"bytes"}
		]},
		{"type":"function","name":"ProxyUnlock","inputs":[
			{"name":"id","type":"hash"},
			{"name":"destination","type":"address"},
			{"name":"signature","type":"bytes"}
		]},
		{"type":"function","name":"CreateWithReclaimLock", "inputs":[
			{"name":"expirationTime","type":"int64"},
			{"name":"pointType","type":"uint8"},
			{"name":"pointLock","type":"bytes"},
			{"name":"destination","type":"address"},
			{"name":"reclaimPointType","type":"uint8"},
			{"name":"reclaimPointLock","type":"bytes"}
		]},
		{"type":"function","name":"ReclaimWithSignature","inputs":[
			{"name":"id","type":"hash"},
			{"name":"signature","type":"bytes"}
		]},
		{"type":"variable","name":"ptlcInfo","inputs":[
			{"name":"timeLocked","type":"address"},
			{"name":"tokenStandard","type":"tokenStandard"},
			{"name":"amount","type":"uint256"},
			{"name":"expirationTime", "type":"int64"},
			{"name":"pointType","type":"uint8"},
			{"name":"pointLock","type":"bytes"},
			{"name":"destination","type":"address"}
		]},
		{"type":"variable","name":"ptlcReclaimLock","inputs":[
			{"name":"pointType","type":"uint8"},
			{"name":"pointLock","type":"bytes"}
		]}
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

/// Valid point-lock public key byte length per point type (`PointTypePubKeySizes`).
#[inline]
pub const fn point_type_pub_key_size(point_type: u8) -> Option<u8> {
    match point_type {
        POINT_TYPE_ED25519 => Some(32),
        POINT_TYPE_BIP340 => Some(32),
        POINT_TYPE_SECP256K1_POINT => Some(33),
        _ => None,
    }
}

/// Valid unlock witness byte length per point type (`PointTypeWitnessSizes`).
#[inline]
pub const fn point_type_witness_size(point_type: u8) -> Option<u8> {
    match point_type {
        POINT_TYPE_ED25519 => Some(64),
        POINT_TYPE_BIP340 => Some(64),
        POINT_TYPE_SECP256K1_POINT => Some(32),
        _ => None,
    }
}

/// Parsed ABI of the PTLC embedded contract (`definition.ABIPtlc`).
pub static ABI_PTLC: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_PTLC));

pub const PTLC_INFO_KEY_PREFIX: [u8; 1] = [1];
pub const PTLC_RECLAIM_LOCK_KEY_PREFIX: [u8; 1] = [2];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePtlcParam {
    #[serde(rename = "expirationTime")]
    pub expiration_time: i64,
    #[serde(rename = "pointType")]
    pub point_type: u8,
    #[serde(rename = "pointLock", with = "bytes_base64")]
    pub point_lock: Vec<u8>,
    #[serde(rename = "destination")]
    pub destination: Address,
}

impl CreatePtlcParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_PTLC
            .unpack_method(CREATE_PTLC_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            expiration_time: vals.next().unwrap().into_i64()?,
            point_type: vals.next().unwrap().into_u8()?,
            point_lock: vals.next().unwrap().into_bytes()?,
            destination: vals.next().unwrap().into_address()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PTLC.pack_method(
            CREATE_PTLC_METHOD_NAME,
            &[
                self.expiration_time.into(),
                self.point_type.into(),
                AbiValue::Bytes(self.point_lock.clone()),
                self.destination.into(),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtlcInfo {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "timeLocked")]
    pub time_locked: Address,
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
    #[serde(rename = "amount", with = "bigint_string_strict")]
    pub amount: BigInt,
    #[serde(rename = "expirationTime")]
    pub expiration_time: i64,
    #[serde(rename = "pointType")]
    pub point_type: u8,
    #[serde(rename = "pointLock", with = "bytes_base64")]
    pub point_lock: Vec<u8>,
    #[serde(rename = "destination")]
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
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PTLC.pack_variable(
            VARIABLE_NAME_PTLC_INFO,
            &[
                self.time_locked.into(),
                self.token_standard.into(),
                AbiValue::from(&self.amount),
                self.expiration_time.into(),
                self.point_type.into(),
                AbiValue::Bytes(self.point_lock.clone()),
                self.destination.into(),
            ],
        )?;
        db.put(&get_ptlc_info_key(self.id), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_ptlc_info_key(self.id))?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlockPtlcParam {
    pub id: Hash,
    pub signature: Vec<u8>,
}

impl UnlockPtlcParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_PTLC
            .unpack_method(UNLOCK_PTLC_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: vals.next().unwrap().into_hash()?,
            signature: vals.next().unwrap().into_bytes()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PTLC.pack_method(
            UNLOCK_PTLC_METHOD_NAME,
            &[self.id.into(), AbiValue::Bytes(self.signature.clone())],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyUnlockPtlcParam {
    pub id: Hash,
    pub destination: Address,
    pub signature: Vec<u8>,
}

impl ProxyUnlockPtlcParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_PTLC
            .unpack_method(PROXY_UNLOCK_PTLC_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: vals.next().unwrap().into_hash()?,
            destination: vals.next().unwrap().into_address()?,
            signature: vals.next().unwrap().into_bytes()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PTLC.pack_method(
            PROXY_UNLOCK_PTLC_METHOD_NAME,
            &[
                self.id.into(),
                self.destination.into(),
                AbiValue::Bytes(self.signature.clone()),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWithReclaimLockPtlcParam {
    #[serde(rename = "expirationTime")]
    pub expiration_time: i64,
    #[serde(rename = "pointType")]
    pub point_type: u8,
    #[serde(rename = "pointLock", with = "bytes_base64")]
    pub point_lock: Vec<u8>,
    #[serde(rename = "destination")]
    pub destination: Address,
    #[serde(rename = "reclaimPointType")]
    pub reclaim_point_type: u8,
    #[serde(rename = "reclaimPointLock", with = "bytes_base64")]
    pub reclaim_point_lock: Vec<u8>,
}

impl CreateWithReclaimLockPtlcParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_PTLC
            .unpack_method(CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            expiration_time: vals.next().unwrap().into_i64()?,
            point_type: vals.next().unwrap().into_u8()?,
            point_lock: vals.next().unwrap().into_bytes()?,
            destination: vals.next().unwrap().into_address()?,
            reclaim_point_type: vals.next().unwrap().into_u8()?,
            reclaim_point_lock: vals.next().unwrap().into_bytes()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PTLC.pack_method(
            CREATE_WITH_RECLAIM_LOCK_PTLC_METHOD_NAME,
            &[
                self.expiration_time.into(),
                self.point_type.into(),
                AbiValue::Bytes(self.point_lock.clone()),
                self.destination.into(),
                self.reclaim_point_type.into(),
                AbiValue::Bytes(self.reclaim_point_lock.clone()),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimWithSignaturePtlcParam {
    pub id: Hash,
    pub signature: Vec<u8>,
}

impl ReclaimWithSignaturePtlcParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_PTLC
            .unpack_method(RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: vals.next().unwrap().into_hash()?,
            signature: vals.next().unwrap().into_bytes()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_PTLC.pack_method(
            RECLAIM_WITH_SIGNATURE_PTLC_METHOD_NAME,
            &[self.id.into(), AbiValue::Bytes(self.signature.clone())],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtlcReclaimLock {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "pointType")]
    pub point_type: u8,
    #[serde(rename = "pointLock", with = "bytes_base64")]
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
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_PTLC.pack_variable(
            VARIABLE_NAME_PTLC_RECLAIM_LOCK,
            &[
                self.point_type.into(),
                AbiValue::Bytes(self.point_lock.clone()),
            ],
        )?;
        db.put(&get_ptlc_reclaim_lock_key(self.id), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_ptlc_reclaim_lock_key(self.id))?;
        Ok(())
    }
}

pub fn get_ptlc_reclaim_lock_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[&PTLC_RECLAIM_LOCK_KEY_PREFIX, hash.bytes()])
}

pub fn get_ptlc_reclaim_lock(db: &dyn Db, id: Hash) -> Result<PtlcReclaimLock, DefinitionError> {
    let data = db.get(&get_ptlc_reclaim_lock_key(id))?;
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PTLC
        .unpack_variable(VARIABLE_NAME_PTLC_RECLAIM_LOCK, &data)?
        .into_iter();
    let point_type = vals.next().unwrap().into_u8()?;
    let point_lock = vals.next().unwrap().into_bytes()?;
    Ok(PtlcReclaimLock {
        id,
        point_type,
        point_lock,
    })
}

/// Returns the 32-byte SHA3-256 message digest a PTLC reclaim signature must sign.
pub fn get_ptlc_reclaim_message(
    chain_identifier: u64,
    reclaim_point_type: u8,
    entry: &PtlcInfo,
) -> [u8; 32] {
    let chain_bytes = uint64_to_bytes(chain_identifier);
    let amount_bytes = big_int_to_bytes(&entry.amount);
    let exp_bytes = uint64_to_bytes(entry.expiration_time as u64);
    let preimage = join_bytes(&[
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
    ]);
    crypto::hash_bytes(&preimage)
}

/// Returns the 32-byte SHA3-256 message digest a PTLC unlock signature must sign.
pub fn get_ptlc_unlock_message(
    chain_identifier: u64,
    point_type: u8,
    id: Hash,
    destination: Address,
) -> [u8; 32] {
    let chain_bytes = uint64_to_bytes(chain_identifier);
    let preimage = join_bytes(&[
        PTLC_UNLOCK_MESSAGE_DOMAIN.as_bytes(),
        &chain_bytes,
        PTLC_CONTRACT.bytes(),
        &[point_type],
        id.bytes(),
        destination.bytes(),
    ]);
    crypto::hash_bytes(&preimage)
}

pub fn get_ptlc_info_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[&PTLC_INFO_KEY_PREFIX, hash.bytes()])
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
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_PTLC
        .unpack_variable(VARIABLE_NAME_PTLC_INFO, data)?
        .into_iter();
    let time_locked = vals.next().unwrap().into_address()?;
    let token_standard = vals.next().unwrap().into_token_standard()?;
    let amount = vals.next().unwrap().into_big_int()?;
    let expiration_time = vals.next().unwrap().into_i64()?;
    let point_type = vals.next().unwrap().into_u8()?;
    let point_lock = vals.next().unwrap().into_bytes()?;
    let destination = vals.next().unwrap().into_address()?;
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

pub fn get_ptlc_info(db: &dyn Db, id: Hash) -> Result<PtlcInfo, DefinitionError> {
    let key = get_ptlc_info_key(id);
    let data = db.get(&key)?;
    parse_ptlc_info(&key, &data)
}
