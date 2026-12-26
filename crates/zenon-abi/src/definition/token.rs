//! Token embedded-contract ABI, method params, and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/token.go`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zenon_common::math::I512;
use zenon_common::storage::{KvRead, KvWrite};
use zenon_common::types::{Address, ZenonTokenStandard};

use crate::abi::{AbiContract, GoString};

use super::error::DefinitionError;
use super::macros::{
    collect_skip_nonexistent, decode_var_values, get_or_empty, key_with_prefix,
    unmarshal_prefixed_zts,
};
use super::serde_helpers::bigint_number;

pub const JSON_TOKEN: &str = r#"[
	{"type":"function","name":"IssueToken","inputs":[{"name":"tokenName","type":"string"},{"name":"tokenSymbol","type":"string"},{"name":"tokenDomain","type":"string"},{"name":"totalSupply","type":"uint256"},{"name":"maxSupply","type":"uint256"},{"name":"decimals","type":"uint8"},{"name":"isMintable","type":"bool"},{"name":"isBurnable","type":"bool"},{"name":"isUtility","type":"bool"}]},
	{"type":"function","name":"Mint","inputs":[{"name":"tokenStandard","type":"tokenStandard"},{"name":"amount","type":"uint256"},{"name":"receiveAddress","type":"address"}]},
	{"type":"function","name":"Burn","inputs":[]},
	{"type":"function","name":"UpdateToken","inputs":[{"name":"tokenStandard","type":"tokenStandard"},{"name":"owner","type":"address"},{"name":"isMintable","type":"bool"},{"name":"isBurnable","type":"bool"}]},
	{"type":"variable","name":"tokenInfo","inputs":[{"name":"owner","type":"address"},{"name":"tokenName","type":"string"},{"name":"tokenSymbol","type":"string"},{"name":"tokenDomain","type":"string"},{"name":"totalSupply","type":"uint256"},{"name":"maxSupply","type":"uint256"},{"name":"decimals","type":"uint8"},{"name":"isMintable","type":"bool"},{"name":"isBurnable","type":"bool"},{"name":"isUtility","type":"bool"}]}
]"#;

pub const ISSUE_METHOD_NAME: &str = "IssueToken";
pub const MINT_METHOD_NAME: &str = "Mint";
pub const BURN_METHOD_NAME: &str = "Burn";
pub const UPDATE_TOKEN_METHOD_NAME: &str = "UpdateToken";
pub const TOKEN_INFO_VARIABLE_NAME: &str = "tokenInfo";

pub static ABI_TOKEN: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json(JSON_TOKEN).expect("valid static embedded ABI JSON"));

pub const TOKEN_INFO_KEY_PREFIX: [u8; 1] = [1];

abi_params!(
    ABI_TOKEN,
    ISSUE_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct IssueParam {
        pub token_name: GoString,
        pub token_symbol: GoString,
        pub token_domain: GoString,
        pub total_supply: I512,
        pub max_supply: I512,
        pub decimals: u8,
        pub is_mintable: bool,
        pub is_burnable: bool,
        pub is_utility: bool,
    }
);

abi_params!(
    ABI_TOKEN,
    MINT_METHOD_NAME,
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct MintParam {
        pub token_standard: ZenonTokenStandard,
        pub amount: I512,
        pub receive_address: Address,
    }
);

abi_params!(
    ABI_TOKEN,
    UPDATE_TOKEN_METHOD_NAME,
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct UpdateTokenParam {
        pub token_standard: ZenonTokenStandard,
        pub owner: Address,
        pub is_mintable: bool,
        pub is_burnable: bool,
    }
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenInfo {
    pub owner: Address,
    pub token_name: GoString,
    pub token_symbol: GoString,
    pub token_domain: GoString,
    #[serde(with = "bigint_number")]
    pub total_supply: I512,
    #[serde(with = "bigint_number")]
    pub max_supply: I512,
    pub decimals: u8,
    pub is_mintable: bool,
    pub is_burnable: bool,
    pub is_utility: bool,
    pub token_standard: ZenonTokenStandard,
}

impl TokenInfo {
    pub fn save(&self, db: &mut dyn KvWrite) -> Result<(), DefinitionError> {
        let data = ABI_TOKEN.pack_variable(
            TOKEN_INFO_VARIABLE_NAME,
            abi_vals![
                self.owner,
                self.token_name,
                self.token_symbol,
                self.token_domain,
                self.total_supply,
                self.max_supply,
                self.decimals,
                self.is_mintable,
                self.is_burnable,
                self.is_utility
            ],
        )?;
        db.put(&get_token_info_key(self.token_standard), &data)?;
        Ok(())
    }
}

pub fn get_token_info_key(ts: ZenonTokenStandard) -> Vec<u8> {
    key_with_prefix(TOKEN_INFO_KEY_PREFIX[0], &[ts.bytes()])
}

pub(super) fn parse_token_info(key: &[u8], data: &[u8]) -> Result<TokenInfo, DefinitionError> {
    let mut vals = decode_var_values(&ABI_TOKEN, TOKEN_INFO_VARIABLE_NAME, data)?;
    let token_standard = unmarshal_prefixed_zts(
        key,
        TOKEN_INFO_KEY_PREFIX[0],
        "invalid key! Not token info key",
    )?;
    Ok(TokenInfo {
        owner: abi_next!(vals),
        token_name: abi_next!(vals),
        token_symbol: abi_next!(vals),
        token_domain: abi_next!(vals),
        total_supply: abi_next!(vals),
        max_supply: abi_next!(vals),
        decimals: abi_next!(vals),
        is_mintable: abi_next!(vals),
        is_burnable: abi_next!(vals),
        is_utility: abi_next!(vals),
        token_standard,
    })
}

pub fn get_token_info(
    db: &dyn KvRead,
    ts: ZenonTokenStandard,
) -> Result<TokenInfo, DefinitionError> {
    let key = get_token_info_key(ts);
    parse_token_info(&key, &get_or_empty(db, &key)?)
}

pub fn get_token_info_list(db: &dyn KvRead) -> Result<Vec<TokenInfo>, DefinitionError> {
    collect_skip_nonexistent(db, &TOKEN_INFO_KEY_PREFIX, parse_token_info)
}
