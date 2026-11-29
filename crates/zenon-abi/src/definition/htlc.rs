//! HTLC embedded-contract ABI, method params, and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/htlc.go`.

use std::fmt;
use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::crypto::encode_base64_std;
use zenon_common::db::Db;
use zenon_common::types::{Address, Hash, ZenonTokenStandard};

use crate::abi::{AbiContract, AbiValue};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::serde_helpers::{bigint_string, bytes_base64};

pub const JSON_HTLC: &str = r#"
	[
		{"type":"function","name":"Create", "inputs":[
			{"name":"hashLocked","type":"address"},
			{"name":"expirationTime","type":"int64"},
			{"name":"hashType","type":"uint8"},
			{"name":"keyMaxSize","type":"uint8"},
			{"name":"hashLock","type":"bytes"}
		]},
		{"type":"function","name":"Reclaim","inputs":[
			{"name":"id","type":"hash"}
		]},
		{"type":"function","name":"Unlock","inputs":[
			{"name":"id","type":"hash"},
			{"name":"preimage","type":"bytes"}
		]},

		{"type":"variable","name":"htlcInfo","inputs":[
			{"name":"timeLocked","type":"address"},
			{"name":"hashLocked","type":"address"},
			{"name":"tokenStandard","type":"tokenStandard"},
			{"name":"amount","type":"uint256"},
			{"name":"expirationTime", "type":"int64"},
			{"name":"hashType","type":"uint8"},
			{"name":"keyMaxSize","type":"uint8"},
			{"name":"hashLock","type":"bytes"}
		]},

		{"type":"function","name":"DenyProxyUnlock","inputs":[]},
		{"type":"function","name":"AllowProxyUnlock","inputs":[]},

		{"type":"variable","name":"htlcProxyUnlockInfo","inputs":[
			{"name":"allowed","type":"bool"}
		]}
	]"#;

pub const CREATE_HTLC_METHOD_NAME: &str = "Create";
pub const RECLAIM_HTLC_METHOD_NAME: &str = "Reclaim";
pub const UNLOCK_HTLC_METHOD_NAME: &str = "Unlock";
pub const DENY_HTLC_PROXY_UNLOCK_METHOD_NAME: &str = "DenyProxyUnlock";
pub const ALLOW_HTLC_PROXY_UNLOCK_METHOD_NAME: &str = "AllowProxyUnlock";

pub const VARIABLE_NAME_HTLC_INFO: &str = "htlcInfo";
pub const VARIABLE_NAME_HTLC_PROXY_UNLOCK_INFO: &str = "htlcProxyUnlockInfo";

pub const HASH_TYPE_SHA3: u8 = 0;
pub const HASH_TYPE_SHA256: u8 = 1;

/// Returns the digest size in bytes for a valid HTLC hash type (`32` for SHA3/SHA256).
#[inline]
pub const fn hash_type_digest_size(hash_type: u8) -> Option<u8> {
    match hash_type {
        HASH_TYPE_SHA3 | HASH_TYPE_SHA256 => Some(32),
        _ => None,
    }
}

/// Parsed ABI of the HTLC embedded contract (`definition.ABIHtlc`).
pub static ABI_HTLC: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_HTLC));

pub const HTLC_INFO_KEY_PREFIX: [u8; 1] = [1];
pub const HTLC_PROXY_UNLOCK_INFO_KEY_PREFIX: [u8; 1] = [2];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateHtlcParam {
    #[serde(rename = "hashLocked")]
    pub hash_locked: Address,
    #[serde(rename = "expirationTime")]
    pub expiration_time: i64,
    #[serde(rename = "hashType")]
    pub hash_type: u8,
    #[serde(rename = "keyMaxSize")]
    pub key_max_size: u8,
    #[serde(rename = "hashLock", with = "bytes_base64")]
    pub hash_lock: Vec<u8>,
}

impl CreateHtlcParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_HTLC
            .unpack_method(CREATE_HTLC_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            hash_locked: vals.next().unwrap().into_address()?,
            expiration_time: vals.next().unwrap().into_i64()?,
            hash_type: vals.next().unwrap().into_u8()?,
            key_max_size: vals.next().unwrap().into_u8()?,
            hash_lock: vals.next().unwrap().into_bytes()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_HTLC.pack_method(
            CREATE_HTLC_METHOD_NAME,
            &[
                self.hash_locked.into(),
                self.expiration_time.into(),
                self.hash_type.into(),
                self.key_max_size.into(),
                AbiValue::Bytes(self.hash_lock.clone()),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlockHtlcParam {
    pub id: Hash,
    pub preimage: Vec<u8>,
}

impl UnlockHtlcParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_HTLC
            .unpack_method(UNLOCK_HTLC_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            id: vals.next().unwrap().into_hash()?,
            preimage: vals.next().unwrap().into_bytes()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_HTLC.pack_method(
            UNLOCK_HTLC_METHOD_NAME,
            &[self.id.into(), AbiValue::Bytes(self.preimage.clone())],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtlcInfo {
    #[serde(rename = "id")]
    pub id: Hash,
    #[serde(rename = "timeLocked")]
    pub time_locked: Address,
    #[serde(rename = "hashLocked")]
    pub hash_locked: Address,
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
    #[serde(rename = "amount", with = "bigint_string")]
    pub amount: BigInt,
    #[serde(rename = "expirationTime")]
    pub expiration_time: i64,
    #[serde(rename = "hashType")]
    pub hash_type: u8,
    #[serde(rename = "keyMaxSize")]
    pub key_max_size: u8,
    #[serde(rename = "hashLock", with = "bytes_base64")]
    pub hash_lock: Vec<u8>,
}

impl fmt::Display for HtlcInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Id:{} TimeLocked:{} HashLocked:{} TokenStandard:{} Amount:{} ExpirationTime:{} HashType:{} KeyMaxSize:{} HashLock:{}",
            self.id,
            self.time_locked,
            self.hash_locked,
            self.token_standard,
            self.amount,
            self.expiration_time,
            self.hash_type,
            self.key_max_size,
            encode_base64_std(&self.hash_lock)
        )
    }
}

impl HtlcInfo {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_HTLC.pack_variable(
            VARIABLE_NAME_HTLC_INFO,
            &[
                self.time_locked.into(),
                self.hash_locked.into(),
                self.token_standard.into(),
                AbiValue::from(&self.amount),
                self.expiration_time.into(),
                self.hash_type.into(),
                self.key_max_size.into(),
                AbiValue::Bytes(self.hash_lock.clone()),
            ],
        )?;
        db.put(&get_htlc_info_key(self.id), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_htlc_info_key(self.id))?;
        Ok(())
    }
}

pub fn get_htlc_info_key(hash: Hash) -> Vec<u8> {
    join_bytes(&[&HTLC_INFO_KEY_PREFIX, hash.bytes()])
}

fn unmarshal_htlc_info_key(key: &[u8]) -> Result<Hash, DefinitionError> {
    if key.first() != Some(&HTLC_INFO_KEY_PREFIX[0]) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not htlc info key".to_owned(),
        ));
    }
    Ok(Hash::from_bytes(&key[1..])?)
}

fn parse_htlc_info(key: &[u8], data: &[u8]) -> Result<HtlcInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_HTLC
        .unpack_variable(VARIABLE_NAME_HTLC_INFO, data)?
        .into_iter();
    let time_locked = vals.next().unwrap().into_address()?;
    let hash_locked = vals.next().unwrap().into_address()?;
    let token_standard = vals.next().unwrap().into_token_standard()?;
    let amount = vals.next().unwrap().into_big_int()?;
    let expiration_time = vals.next().unwrap().into_i64()?;
    let hash_type = vals.next().unwrap().into_u8()?;
    let key_max_size = vals.next().unwrap().into_u8()?;
    let hash_lock = vals.next().unwrap().into_bytes()?;
    let id = unmarshal_htlc_info_key(key)?;
    Ok(HtlcInfo {
        id,
        time_locked,
        hash_locked,
        token_standard,
        amount,
        expiration_time,
        hash_type,
        key_max_size,
        hash_lock,
    })
}

pub fn get_htlc_info(db: &dyn Db, id: Hash) -> Result<HtlcInfo, DefinitionError> {
    let key = get_htlc_info_key(id);
    let data = db.get(&key)?;
    parse_htlc_info(&key, &data)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HtlcProxyUnlockInfo {
    pub address: Address,
    pub allowed: bool,
}

impl HtlcProxyUnlockInfo {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data =
            ABI_HTLC.pack_variable(VARIABLE_NAME_HTLC_PROXY_UNLOCK_INFO, &[self.allowed.into()])?;
        db.put(&get_htlc_proxy_unlock_info_key(self.address), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        db.delete(&get_htlc_proxy_unlock_info_key(self.address))?;
        Ok(())
    }
}

pub fn get_htlc_proxy_unlock_info_key(address: Address) -> Vec<u8> {
    join_bytes(&[&HTLC_PROXY_UNLOCK_INFO_KEY_PREFIX, address.bytes()])
}

fn unmarshal_htlc_proxy_unlock_info_key(key: &[u8]) -> Result<Address, DefinitionError> {
    if key.first() != Some(&HTLC_PROXY_UNLOCK_INFO_KEY_PREFIX[0]) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not htlc proxy-unlock info key".to_owned(),
        ));
    }
    Ok(Address::from_bytes(&key[1..])?)
}

fn parse_htlc_proxy_unlock_info(
    key: &[u8],
    data: &[u8],
) -> Result<HtlcProxyUnlockInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_HTLC
        .unpack_variable(VARIABLE_NAME_HTLC_PROXY_UNLOCK_INFO, data)?
        .into_iter();
    let allowed = vals.next().unwrap().into_bool()?;
    let address = unmarshal_htlc_proxy_unlock_info_key(key)?;
    Ok(HtlcProxyUnlockInfo { address, allowed })
}

pub fn get_htlc_proxy_unlock_info(
    db: &dyn Db,
    address: Address,
) -> Result<HtlcProxyUnlockInfo, DefinitionError> {
    let key = get_htlc_proxy_unlock_info_key(address);
    let data = db.get(&key)?;
    parse_htlc_proxy_unlock_info(&key, &data)
}
