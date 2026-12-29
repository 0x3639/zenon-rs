//! Swap embedded-contract ABI and storage types (bare 32-byte keys with no prefix).
//!
//! 1:1 port of Go `vm/embedded/definition/swap.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::math::I512;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::Hash;

use crate::abi::{AbiContract, GoString};

use super::error::DefinitionError;
use super::macros::{decode_var_values, get_or_empty, scan_prefix};
use super::serde_helpers::bigint_number;

pub const JSON_SWAP: &str = r#"[
	{"type":"function","name":"RetrieveAssets","inputs":[{"name":"publicKey","type":"string"},{"name":"signature","type":"string"}]},
	{"type":"variable","name":"swapEntry","inputs":[{"name":"znn","type":"uint256"},{"name":"qsr","type":"uint256"}]}
]"#;

pub const RETRIEVE_ASSETS_METHOD_NAME: &str = "RetrieveAssets";
pub const SWAP_ENTRY_VARIABLE_NAME: &str = "swapEntry";

pub static ABI_SWAP: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_SWAP).expect("valid static embedded ABI JSON"));

abi_params!(
    ABI_SWAP,
    RETRIEVE_ASSETS_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    pub struct ParamRetrieveAssets {
        pub public_key: GoString,
        pub signature: GoString,
    }
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapAssets {
    #[serde(rename = "keyIdHash")]
    pub key_id_hash: Hash,
    #[serde(rename = "znn", with = "bigint_number")]
    pub znn: I512,
    #[serde(rename = "qsr", with = "bigint_number")]
    pub qsr: I512,
}

impl SwapAssets {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data =
            ABI_SWAP.pack_variable(SWAP_ENTRY_VARIABLE_NAME, abi_vals![self.znn, self.qsr])?;
        db.put(&get_swap_assets_key(self.key_id_hash), &data)?;
        Ok(())
    }
}

/// Swap entries are keyed by bare 32-byte `key_id_hash` with NO prefix byte.
pub fn get_swap_assets_key(key_id_hash: Hash) -> Vec<u8> {
    key_id_hash.bytes().to_vec()
}

pub(super) fn parse_swap_assets(data: &[u8], key: &[u8]) -> Result<SwapAssets, DefinitionError> {
    let mut vals = decode_var_values(&ABI_SWAP, SWAP_ENTRY_VARIABLE_NAME, data)?;
    Ok(SwapAssets {
        znn: abi_next!(vals),
        qsr: abi_next!(vals),
        key_id_hash: Hash::from_bytes(key)?,
    })
}

pub fn get_swap_assets_by_key_id_hash(
    db: &dyn KvRead,
    key_id_hash: Hash,
) -> Result<SwapAssets, DefinitionError> {
    let key = get_swap_assets_key(key_id_hash);
    parse_swap_assets(&get_or_empty(db, &key)?, &key)
}

/// Returns every stored swap balance, skipping empty-value keys.
pub fn get_swap_assets(db: &dyn KvRead) -> Result<Vec<SwapAssets>, DefinitionError> {
    let mut list = Vec::new();
    scan_prefix(db, &[], |key, val| {
        if !val.is_empty() {
            list.push(parse_swap_assets(val, key)?);
        }
        Ok(())
    })?;
    Ok(list)
}
