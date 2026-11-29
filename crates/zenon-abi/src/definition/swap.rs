//! Swap embedded-contract ABI and storage types (bare 32-byte keys with no prefix).
//!
//! 1:1 port of Go `vm/embedded/definition/swap.go`.

use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::db::{Db, DbError};
use zenon_common::types::Hash;

use crate::abi::{AbiContract, AbiValue, GoString};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::serde_helpers::bigint_number;

pub const JSON_SWAP: &str = r#"
	[
		{"type":"function","name":"RetrieveAssets", "inputs":[{"name":"publicKey","type":"string"},{"name":"signature","type":"string"}]},
		{"type":"variable","name":"swapEntry", "inputs":[
			{"name":"znn","type":"uint256"}, 
			{"name":"qsr","type":"uint256"}
		]}
	]"#;

pub const RETRIEVE_ASSETS_METHOD_NAME: &str = "RetrieveAssets";
pub const SWAP_ENTRY_VARIABLE_NAME: &str = "swapEntry";

/// Parsed ABI of the swap embedded contract (`definition.ABISwap`).
pub static ABI_SWAP: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_SWAP));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ParamRetrieveAssets {
    pub public_key: GoString,
    pub signature: GoString,
}

impl ParamRetrieveAssets {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_SWAP
            .unpack_method(RETRIEVE_ASSETS_METHOD_NAME, input)?
            .into_iter();
        let public_key = vals.next().unwrap().into_go_string()?;
        let signature = vals.next().unwrap().into_go_string()?;
        Ok(Self {
            public_key,
            signature,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_SWAP.pack_method(
            RETRIEVE_ASSETS_METHOD_NAME,
            &[
                AbiValue::from(&self.public_key),
                AbiValue::from(&self.signature),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapAssets {
    #[serde(rename = "keyIdHash")]
    pub key_id_hash: Hash,
    #[serde(rename = "znn", with = "bigint_number")]
    pub znn: BigInt,
    #[serde(rename = "qsr", with = "bigint_number")]
    pub qsr: BigInt,
}

impl SwapAssets {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_SWAP.pack_variable(
            SWAP_ENTRY_VARIABLE_NAME,
            &[AbiValue::from(&self.znn), AbiValue::from(&self.qsr)],
        )?;
        db.put(&get_swap_assets_key(self.key_id_hash), &data)?;
        Ok(())
    }
}

/// Swap entries are keyed by bare 32-byte `key_id_hash` with NO prefix byte.
pub fn get_swap_assets_key(key_id_hash: Hash) -> Vec<u8> {
    key_id_hash.bytes().to_vec()
}

fn parse_swap_assets(data: &[u8], key: &[u8]) -> Result<SwapAssets, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let mut vals = ABI_SWAP
        .unpack_variable(SWAP_ENTRY_VARIABLE_NAME, data)?
        .into_iter();
    let znn = vals.next().unwrap().into_big_int()?;
    let qsr = vals.next().unwrap().into_big_int()?;
    let key_id_hash = Hash::from_bytes(key)?;
    Ok(SwapAssets {
        key_id_hash,
        znn,
        qsr,
    })
}

pub fn get_swap_assets_by_key_id_hash(
    db: &dyn Db,
    key_id_hash: Hash,
) -> Result<SwapAssets, DefinitionError> {
    let key = get_swap_assets_key(key_id_hash);
    let data = db.get(&key)?;
    parse_swap_assets(&data, &key)
}

/// Returns every stored swap balance, skipping empty-value keys.
pub fn get_swap_assets(db: &dyn Db) -> Result<Vec<SwapAssets>, DefinitionError> {
    let mut iterator = db.new_iterator(&[]);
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
        let val = iterator.value().unwrap_or(&[]);
        if val.is_empty() {
            continue;
        }
        let key = iterator.key().unwrap_or(&[]);
        match parse_swap_assets(val, key) {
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
