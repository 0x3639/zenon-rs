//! Token embedded-contract ABI, method params, and storage types.
//!
//! 1:1 port of Go `vm/embedded/definition/token.go`.

use std::sync::LazyLock;

use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use zenon_common::bytes::join_bytes;
use zenon_common::db::{Db, DbError};
use zenon_common::types::{Address, ZenonTokenStandard};

use crate::abi::{AbiContract, AbiValue, GoString};
use crate::constants::VmError;

use super::error::DefinitionError;
use super::serde_helpers::bigint_number;

pub const JSON_TOKEN: &str = r#"
	[
		{"type":"function","name":"IssueToken","inputs":[{"name":"tokenName","type":"string"},{"name":"tokenSymbol","type":"string"},{"name":"tokenDomain","type":"string"},{"name":"totalSupply","type":"uint256"},{"name":"maxSupply","type":"uint256"},{"name":"decimals","type":"uint8"},{"name":"isMintable","type":"bool"},{"name":"isBurnable","type":"bool"},{"name":"isUtility","type":"bool"}]},
		{"type":"function","name":"Mint","inputs":[{"name":"tokenStandard","type":"tokenStandard"},{"name":"amount","type":"uint256"},{"name":"receiveAddress","type":"address"}]},
		{"type":"function","name":"Burn","inputs":[]},
		{"type":"function","name":"UpdateToken","inputs":[{"name":"tokenStandard","type":"tokenStandard"},{"name":"owner","type":"address"},{"name":"isMintable","type":"bool"},{"name":"isBurnable","type":"bool"}]},

		{"type":"variable","name":"tokenInfo","inputs":[
			{"name":"owner","type":"address"},
			{"name":"tokenName","type":"string"},
			{"name":"tokenSymbol","type":"string"},
			{"name":"tokenDomain","type":"string"},
			{"name":"totalSupply","type":"uint256"},
			{"name":"maxSupply","type":"uint256"},
			{"name":"decimals","type":"uint8"},
			{"name":"isMintable","type":"bool"},
			{"name":"isBurnable","type":"bool"},
			{"name":"isUtility","type":"bool"}]}
	]"#;

pub const ISSUE_METHOD_NAME: &str = "IssueToken";
pub const MINT_METHOD_NAME: &str = "Mint";
pub const BURN_METHOD_NAME: &str = "Burn";
pub const UPDATE_TOKEN_METHOD_NAME: &str = "UpdateToken";
pub const TOKEN_INFO_VARIABLE_NAME: &str = "tokenInfo";

/// Parsed ABI of the token embedded contract (`definition.ABIToken`).
pub static ABI_TOKEN: LazyLock<AbiContract> =
    LazyLock::new(|| AbiContract::from_json_panic(JSON_TOKEN));

pub const TOKEN_INFO_KEY_PREFIX: [u8; 1] = [1];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueParam {
    pub token_name: GoString,
    pub token_symbol: GoString,
    pub token_domain: GoString,
    pub total_supply: BigInt,
    pub max_supply: BigInt,
    pub decimals: u8,
    pub is_mintable: bool,
    pub is_burnable: bool,
    pub is_utility: bool,
}

impl IssueParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_TOKEN
            .unpack_method(ISSUE_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            token_name: vals.next().unwrap().into_go_string()?,
            token_symbol: vals.next().unwrap().into_go_string()?,
            token_domain: vals.next().unwrap().into_go_string()?,
            total_supply: vals.next().unwrap().into_big_int()?,
            max_supply: vals.next().unwrap().into_big_int()?,
            decimals: vals.next().unwrap().into_u8()?,
            is_mintable: vals.next().unwrap().into_bool()?,
            is_burnable: vals.next().unwrap().into_bool()?,
            is_utility: vals.next().unwrap().into_bool()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_TOKEN.pack_method(
            ISSUE_METHOD_NAME,
            &[
                AbiValue::from(&self.token_name),
                AbiValue::from(&self.token_symbol),
                AbiValue::from(&self.token_domain),
                AbiValue::from(&self.total_supply),
                AbiValue::from(&self.max_supply),
                self.decimals.into(),
                self.is_mintable.into(),
                self.is_burnable.into(),
                self.is_utility.into(),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintParam {
    pub token_standard: ZenonTokenStandard,
    pub amount: BigInt,
    pub receive_address: Address,
}

impl MintParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_TOKEN
            .unpack_method(MINT_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            token_standard: vals.next().unwrap().into_token_standard()?,
            amount: vals.next().unwrap().into_big_int()?,
            receive_address: vals.next().unwrap().into_address()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_TOKEN.pack_method(
            MINT_METHOD_NAME,
            &[
                self.token_standard.into(),
                AbiValue::from(&self.amount),
                self.receive_address.into(),
            ],
        )?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateTokenParam {
    pub token_standard: ZenonTokenStandard,
    pub owner: Address,
    pub is_mintable: bool,
    pub is_burnable: bool,
}

impl UpdateTokenParam {
    pub fn unpack(input: &[u8]) -> Result<Self, DefinitionError> {
        let mut vals = ABI_TOKEN
            .unpack_method(UPDATE_TOKEN_METHOD_NAME, input)?
            .into_iter();
        Ok(Self {
            token_standard: vals.next().unwrap().into_token_standard()?,
            owner: vals.next().unwrap().into_address()?,
            is_mintable: vals.next().unwrap().into_bool()?,
            is_burnable: vals.next().unwrap().into_bool()?,
        })
    }

    pub fn pack(&self) -> Result<Vec<u8>, DefinitionError> {
        Ok(ABI_TOKEN.pack_method(
            UPDATE_TOKEN_METHOD_NAME,
            &[
                self.token_standard.into(),
                self.owner.into(),
                self.is_mintable.into(),
                self.is_burnable.into(),
            ],
        )?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenInfo {
    #[serde(rename = "owner")]
    pub owner: Address,
    #[serde(rename = "tokenName")]
    pub token_name: GoString,
    #[serde(rename = "tokenSymbol")]
    pub token_symbol: GoString,
    #[serde(rename = "tokenDomain")]
    pub token_domain: GoString,
    #[serde(rename = "totalSupply", with = "bigint_number")]
    pub total_supply: BigInt,
    #[serde(rename = "maxSupply", with = "bigint_number")]
    pub max_supply: BigInt,
    #[serde(rename = "decimals")]
    pub decimals: u8,
    #[serde(rename = "isMintable")]
    pub is_mintable: bool,
    #[serde(rename = "isBurnable")]
    pub is_burnable: bool,
    #[serde(rename = "isUtility")]
    pub is_utility: bool,
    #[serde(rename = "tokenStandard")]
    pub token_standard: ZenonTokenStandard,
}

impl TokenInfo {
    pub fn save(&self, db: &dyn Db) -> Result<(), DefinitionError> {
        let data = ABI_TOKEN.pack_variable(
            TOKEN_INFO_VARIABLE_NAME,
            &[
                self.owner.into(),
                AbiValue::from(&self.token_name),
                AbiValue::from(&self.token_symbol),
                AbiValue::from(&self.token_domain),
                AbiValue::from(&self.total_supply),
                AbiValue::from(&self.max_supply),
                self.decimals.into(),
                self.is_mintable.into(),
                self.is_burnable.into(),
                self.is_utility.into(),
            ],
        )?;
        db.put(&get_token_info_key(self.token_standard), &data)?;
        Ok(())
    }
}

pub fn get_token_info_key(ts: ZenonTokenStandard) -> Vec<u8> {
    join_bytes(&[&TOKEN_INFO_KEY_PREFIX, ts.bytes()])
}

fn is_token_info_key(key: &[u8]) -> bool {
    key.first() == Some(&TOKEN_INFO_KEY_PREFIX[0])
}

fn unmarshal_token_info_key(key: &[u8]) -> Result<ZenonTokenStandard, DefinitionError> {
    if !is_token_info_key(key) {
        return Err(DefinitionError::InvalidKey(
            "invalid key! Not token info key".to_owned(),
        ));
    }
    Ok(ZenonTokenStandard::from_bytes(&key[1..])?)
}

fn parse_token_info(key: &[u8], data: &[u8]) -> Result<TokenInfo, DefinitionError> {
    if data.is_empty() {
        return Err(VmError::DataNonExistent.into());
    }
    let token_standard = unmarshal_token_info_key(key)?;
    let mut vals = ABI_TOKEN
        .unpack_variable(TOKEN_INFO_VARIABLE_NAME, data)?
        .into_iter();
    Ok(TokenInfo {
        owner: vals.next().unwrap().into_address()?,
        token_name: vals.next().unwrap().into_go_string()?,
        token_symbol: vals.next().unwrap().into_go_string()?,
        token_domain: vals.next().unwrap().into_go_string()?,
        total_supply: vals.next().unwrap().into_big_int()?,
        max_supply: vals.next().unwrap().into_big_int()?,
        decimals: vals.next().unwrap().into_u8()?,
        is_mintable: vals.next().unwrap().into_bool()?,
        is_burnable: vals.next().unwrap().into_bool()?,
        is_utility: vals.next().unwrap().into_bool()?,
        token_standard,
    })
}

pub fn get_token_info(db: &dyn Db, ts: ZenonTokenStandard) -> Result<TokenInfo, DefinitionError> {
    let key = get_token_info_key(ts);
    let data = db.get(&key)?;
    parse_token_info(&key, &data)
}

pub fn get_token_info_list(db: &dyn Db) -> Result<Vec<TokenInfo>, DefinitionError> {
    let mut iterator = db.new_iterator(&TOKEN_INFO_KEY_PREFIX);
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
        match parse_token_info(key, val) {
            Ok(info) => list.push(info),
            Err(DefinitionError::Vm(VmError::DataNonExistent)) => continue,
            Err(e) => {
                iterator.release();
                return Err(e);
            }
        }
    }
    iterator.release();
    Ok(list)
}
