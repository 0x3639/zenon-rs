//! HTLC embedded-contract ABI, method params, and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/htlc.go`.

use std::fmt;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::encoding::base64::encode_base64_std;
use zenon_common::math::I512;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, Hash, ZenonTokenStandard};

use crate::abi::AbiContract;

use super::error::DefinitionError;
use super::macros::{
    decode_var_values, get_or_empty, key_with_prefix, unmarshal_prefixed_addr,
    unmarshal_prefixed_hash,
};
use super::serde_helpers::{bigint_string, bytes_base64};

pub const JSON_HTLC: &str = r#"[
	{"type":"function","name":"Create","inputs":[{"name":"hashLocked","type":"address"},{"name":"expirationTime","type":"int64"},{"name":"hashType","type":"uint8"},{"name":"keyMaxSize","type":"uint8"},{"name":"hashLock","type":"bytes"}]},
	{"type":"function","name":"Reclaim","inputs":[{"name":"id","type":"hash"}]},
	{"type":"function","name":"Unlock","inputs":[{"name":"id","type":"hash"},{"name":"preimage","type":"bytes"}]},
	{"type":"variable","name":"htlcInfo","inputs":[{"name":"timeLocked","type":"address"},{"name":"hashLocked","type":"address"},{"name":"tokenStandard","type":"tokenStandard"},{"name":"amount","type":"uint256"},{"name":"expirationTime","type":"int64"},{"name":"hashType","type":"uint8"},{"name":"keyMaxSize","type":"uint8"},{"name":"hashLock","type":"bytes"}]},
	{"type":"function","name":"DenyProxyUnlock","inputs":[]},
	{"type":"function","name":"AllowProxyUnlock","inputs":[]},
	{"type":"variable","name":"htlcProxyUnlockInfo","inputs":[{"name":"allowed","type":"bool"}]}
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

#[inline]
pub const fn hash_type_digest_size(hash_type: u8) -> Option<u8> {
    match hash_type {
        HASH_TYPE_SHA3 | HASH_TYPE_SHA256 => Some(32),
        _ => None,
    }
}

pub static ABI_HTLC: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_HTLC).expect("valid static embedded ABI JSON"));

pub const HTLC_INFO_KEY_PREFIX: [u8; 1] = [1];
pub const HTLC_PROXY_UNLOCK_INFO_KEY_PREFIX: [u8; 1] = [2];

abi_params!(
    ABI_HTLC,
    CREATE_HTLC_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    pub struct CreateHtlcParam {
        pub hash_locked: Address,
        pub expiration_time: i64,
        pub hash_type: u8,
        pub key_max_size: u8,
        #[serde(with = "bytes_base64")]
        pub hash_lock: Vec<u8>,
    }
);

abi_params!(
    ABI_HTLC,
    UNLOCK_HTLC_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UnlockHtlcParam {
        pub id: Hash,
        pub preimage: Vec<u8>,
    }
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HtlcInfo {
    pub id: Hash,
    pub time_locked: Address,
    pub hash_locked: Address,
    pub token_standard: ZenonTokenStandard,
    #[serde(with = "bigint_string")]
    pub amount: I512,
    pub expiration_time: i64,
    pub hash_type: u8,
    pub key_max_size: u8,
    #[serde(with = "bytes_base64")]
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
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_HTLC.pack_variable(
            VARIABLE_NAME_HTLC_INFO,
            abi_vals![
                self.time_locked,
                self.hash_locked,
                self.token_standard,
                self.amount,
                self.expiration_time,
                self.hash_type,
                self.key_max_size,
                self.hash_lock
            ],
        )?;
        db.put(&get_htlc_info_key(self.id), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_htlc_info_key(self.id))?;
        Ok(())
    }
}

pub fn get_htlc_info_key(hash: Hash) -> Vec<u8> {
    key_with_prefix(HTLC_INFO_KEY_PREFIX[0], &[hash.bytes()])
}

pub fn get_htlc_info(db: &dyn KvRead, id: Hash) -> Result<HtlcInfo, DefinitionError> {
    let key = get_htlc_info_key(id);
    let mut vals = decode_var_values(&ABI_HTLC, VARIABLE_NAME_HTLC_INFO, &get_or_empty(db, &key)?)?;
    Ok(HtlcInfo {
        time_locked: abi_next!(vals),
        hash_locked: abi_next!(vals),
        token_standard: abi_next!(vals),
        amount: abi_next!(vals),
        expiration_time: abi_next!(vals),
        hash_type: abi_next!(vals),
        key_max_size: abi_next!(vals),
        hash_lock: abi_next!(vals),
        id: unmarshal_prefixed_hash(
            &key,
            HTLC_INFO_KEY_PREFIX[0],
            "invalid key! Not htlc info key",
        )?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HtlcProxyUnlockInfo {
    pub address: Address,
    pub allowed: bool,
}

impl HtlcProxyUnlockInfo {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_HTLC.pack_variable(
            VARIABLE_NAME_HTLC_PROXY_UNLOCK_INFO,
            abi_vals![self.allowed],
        )?;
        db.put(&get_htlc_proxy_unlock_info_key(self.address), &data)?;
        Ok(())
    }

    pub fn delete(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        db.delete(&get_htlc_proxy_unlock_info_key(self.address))?;
        Ok(())
    }
}

pub fn get_htlc_proxy_unlock_info_key(address: Address) -> Vec<u8> {
    key_with_prefix(HTLC_PROXY_UNLOCK_INFO_KEY_PREFIX[0], &[address.bytes()])
}

pub fn get_htlc_proxy_unlock_info(
    db: &dyn KvRead,
    address: Address,
) -> Result<HtlcProxyUnlockInfo, DefinitionError> {
    let key = get_htlc_proxy_unlock_info_key(address);
    let mut vals = decode_var_values(
        &ABI_HTLC,
        VARIABLE_NAME_HTLC_PROXY_UNLOCK_INFO,
        &get_or_empty(db, &key)?,
    )?;
    Ok(HtlcProxyUnlockInfo {
        allowed: abi_next!(vals),
        address: unmarshal_prefixed_addr(
            &key,
            HTLC_PROXY_UNLOCK_INFO_KEY_PREFIX[0],
            "invalid key! Not htlc proxy-unlock info key",
        )?,
    })
}
