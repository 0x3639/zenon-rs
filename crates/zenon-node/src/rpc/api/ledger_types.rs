//! JSON-RPC wire types for the `"ledger"` namespace (`rpc/api/ledger_types.go`).

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::definition::TokenInfo;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::{Chain, ChainError, Genesis as _};
use zenon_common::bytes::string_to_wire_int;
use zenon_common::math::WireInt;
use zenon_common::storage::KvRead;
use zenon_common::types::{AccountHeader, Address, Hash, ZenonTokenStandard};
use zenon_nom::{
    is_send_block, AccountBlock as NomAccountBlock, AccountBlockMarshal as NomAccountBlockMarshal,
    DetailedMomentum as NomDetailedMomentum, Momentum as NomMomentum, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_GENESIS_RECEIVE, MAX_AMOUNT_DIGITS,
};

use crate::rpc::api::errors::err_detailed_momentum_too_large;
use crate::rpc::server::RpcCallError;

/// Momentum-store reads behind the ledger RPC wire conversions (implemented by every
/// [`MomentumStore`]; unit tests decorate it to observe which reads a call performs).
pub trait LedgerReads {
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError>;
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError>;
    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<NomMomentum>, ChainError>;
    fn get_account_block(
        &self,
        header: AccountHeader,
    ) -> Result<Option<NomAccountBlock>, ChainError>;
    fn get_account_block_by_hash(&self, hash: Hash) -> Result<Option<NomAccountBlock>, ChainError>;
    fn get_block_which_receives(&self, hash: Hash) -> Result<Option<NomAccountBlock>, ChainError>;
    fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError>;
    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError>;
    fn prefetch_momentum(&self, momentum: &NomMomentum) -> Result<NomDetailedMomentum, ChainError>;
    /// Iterates `address`'s unreceived send-block hashes until `f` returns `Ok(false)`.
    fn for_each_unreceived(
        &self,
        address: Address,
        f: &mut dyn FnMut(Hash) -> Result<bool, ChainError>,
    ) -> Result<(), ChainError>;
}

impl<S: KvRead> LedgerReads for MomentumStore<S> {
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
        MomentumStore::get_frontier_momentum(self)
    }
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError> {
        MomentumStore::get_momentum_by_height(self, height)
    }
    fn get_momentums_by_height(
        &self,
        height: u64,
        higher: bool,
        count: u64,
    ) -> Result<Vec<NomMomentum>, ChainError> {
        MomentumStore::get_momentums_by_height(self, height, higher, count)
    }
    fn get_account_block(
        &self,
        header: AccountHeader,
    ) -> Result<Option<NomAccountBlock>, ChainError> {
        MomentumStore::get_account_block(self, header)
    }
    fn get_account_block_by_hash(&self, hash: Hash) -> Result<Option<NomAccountBlock>, ChainError> {
        MomentumStore::get_account_block_by_hash(self, hash)
    }
    fn get_block_which_receives(&self, hash: Hash) -> Result<Option<NomAccountBlock>, ChainError> {
        MomentumStore::get_block_which_receives(self, hash)
    }
    fn get_block_confirmation_height(&self, hash: Hash) -> Result<u64, ChainError> {
        MomentumStore::get_block_confirmation_height(self, hash)
    }
    fn get_token_info_by_ts(&self, ts: ZenonTokenStandard) -> Result<TokenInfo, ChainError> {
        MomentumStore::get_token_info_by_ts(self, ts)
    }
    fn prefetch_momentum(&self, momentum: &NomMomentum) -> Result<NomDetailedMomentum, ChainError> {
        MomentumStore::prefetch_momentum(self, momentum)
    }
    fn for_each_unreceived(
        &self,
        address: Address,
        f: &mut dyn FnMut(Hash) -> Result<bool, ChainError>,
    ) -> Result<(), ChainError> {
        self.account_mailbox(address)
            .for_each_unreceived_account_block_hash(f)
    }
}

/// Default byte budget for `ledger.getDetailedMomentumsByHeight` (10 MB).
pub const DETAILED_MOMENTUMS_BYTE_BUDGET: usize = 10 * 1000 * 1000;

/// Wire form of a momentum paired with the account blocks it confirms (`"momentum"`, `"blocks"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailedMomentum {
    #[serde(rename = "blocks")]
    pub account_blocks: Vec<AccountBlock>,
    pub momentum: Momentum,
}

/// Wire form of a ledger momentum extended with its derived `producer` address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Momentum {
    #[serde(flatten)]
    pub inner: NomMomentum,
    #[serde(default)]
    pub producer: Address,
}

/// Compact momentum reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MomentumHeader {
    pub hash: Hash,
    pub height: u64,
    pub timestamp: i64,
}

/// Describes the momentum that confirmed an account block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBlockConfirmationDetail {
    #[serde(rename = "numConfirmations")]
    pub num_confirmations: u64,
    #[serde(rename = "momentumHeight")]
    pub momentum_height: u64,
    #[serde(rename = "momentumHash")]
    pub momentum_hash: Hash,
    #[serde(rename = "momentumTimestamp")]
    pub momentum_timestamp: i64,
}

/// Wire form of a token (`TokenMarshal` renders `totalSupply` and `maxSupply` as base-10 strings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub token_name: String,
    pub token_symbol: String,
    pub token_domain: String,
    pub total_supply: WireInt,
    pub decimals: u8,
    pub owner: Address,
    pub zenon_token_standard: ZenonTokenStandard,
    pub max_supply: WireInt,
    pub is_burnable: bool,
    pub is_mintable: bool,
    pub is_utility: bool,
}

/// JSON wire representation of [`Token`] with stringified supplies.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenMarshal {
    #[serde(rename = "name", default)]
    pub token_name: String,
    #[serde(rename = "symbol", default)]
    pub token_symbol: String,
    #[serde(rename = "domain", default)]
    pub token_domain: String,
    #[serde(rename = "totalSupply", default)]
    pub total_supply: String,
    #[serde(default)]
    pub decimals: u8,
    #[serde(default)]
    pub owner: Address,
    #[serde(rename = "tokenStandard", default)]
    pub zenon_token_standard: ZenonTokenStandard,
    #[serde(rename = "maxSupply", default)]
    pub max_supply: String,
    #[serde(rename = "isBurnable", default)]
    pub is_burnable: bool,
    #[serde(rename = "isMintable", default)]
    pub is_mintable: bool,
    #[serde(rename = "isUtility", default)]
    pub is_utility: bool,
}

impl Token {
    pub fn to_token_marshal(&self) -> TokenMarshal {
        TokenMarshal {
            token_name: self.token_name.clone(),
            token_symbol: self.token_symbol.clone(),
            token_domain: self.token_domain.clone(),
            total_supply: self.total_supply.to_string(),
            decimals: self.decimals,
            owner: self.owner,
            zenon_token_standard: self.zenon_token_standard,
            max_supply: self.max_supply.to_string(),
            is_burnable: self.is_burnable,
            is_mintable: self.is_mintable,
            is_utility: self.is_utility,
        }
    }
}

impl TokenMarshal {
    pub fn check(&self) -> Result<(), String> {
        if self.total_supply.len() > MAX_AMOUNT_DIGITS {
            return Err(format!(
                "totalSupply string has {} characters, more than the {} of the largest valid supply",
                self.total_supply.len(),
                MAX_AMOUNT_DIGITS
            ));
        }
        if self.max_supply.len() > MAX_AMOUNT_DIGITS {
            return Err(format!(
                "maxSupply string has {} characters, more than the {} of the largest valid supply",
                self.max_supply.len(),
                MAX_AMOUNT_DIGITS
            ));
        }
        Ok(())
    }

    pub fn from_token_marshal(&self) -> Token {
        Token {
            token_name: self.token_name.clone(),
            token_symbol: self.token_symbol.clone(),
            token_domain: self.token_domain.clone(),
            total_supply: string_to_wire_int(&self.total_supply),
            decimals: self.decimals,
            owner: self.owner,
            zenon_token_standard: self.zenon_token_standard,
            max_supply: string_to_wire_int(&self.max_supply),
            is_burnable: self.is_burnable,
            is_mintable: self.is_mintable,
            is_utility: self.is_utility,
        }
    }
}

impl Serialize for Token {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_token_marshal().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Token {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = TokenMarshal::deserialize(deserializer)?;
        Ok(aux.from_token_marshal())
    }
}

/// Wire form of a ledger account block enriched with token, confirmation, and paired block.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccountBlock {
    pub block: NomAccountBlock,
    pub token_info: Option<Token>,
    pub confirmation_detail: Option<AccountBlockConfirmationDetail>,
    pub paired_account_block: Option<Box<AccountBlock>>,
    /// Matches Go's distinction between `[]byte(nil)` (`"data": null`, e.g. synthetic
    /// genesis `pairedAccountBlock`) and non-nil empty `[]byte{}` (`"data": ""`).
    pub data_is_null: bool,
}

/// JSON wire representation of [`AccountBlock`] with stringified amounts.
#[derive(Debug, Clone, Deserialize)]
pub struct AccountBlockMarshal {
    #[serde(flatten)]
    pub block: NomAccountBlockMarshal,
    #[serde(rename = "token", default)]
    pub token_info: Option<TokenMarshal>,
    #[serde(rename = "confirmationDetail", default)]
    pub confirmation_detail: Option<AccountBlockConfirmationDetail>,
    #[serde(rename = "pairedAccountBlock", default)]
    pub paired_account_block: Option<Box<AccountBlockMarshal>>,
    #[serde(skip)]
    pub data_is_null: bool,
}

impl Serialize for AccountBlockMarshal {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(flatten)]
            block: &'a NomAccountBlockMarshal,
            #[serde(rename = "token")]
            token_info: &'a Option<TokenMarshal>,
            #[serde(rename = "confirmationDetail")]
            confirmation_detail: &'a Option<AccountBlockConfirmationDetail>,
            #[serde(rename = "pairedAccountBlock")]
            paired_account_block: &'a Option<Box<AccountBlockMarshal>>,
        }
        let wire = Wire {
            block: &self.block,
            token_info: &self.token_info,
            confirmation_detail: &self.confirmation_detail,
            paired_account_block: &self.paired_account_block,
        };
        if !self.data_is_null || !self.block.data.is_empty() {
            return wire.serialize(serializer);
        }
        let mut val = serde_json::to_value(&wire).map_err(serde::ser::Error::custom)?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("data".to_owned(), serde_json::Value::Null);
        }
        val.serialize(serializer)
    }
}

impl AccountBlock {
    pub fn to_account_block_marshal(&self) -> AccountBlockMarshal {
        AccountBlockMarshal {
            block: self.block.to_nom_marshal_json(),
            token_info: self.token_info.as_ref().map(Token::to_token_marshal),
            confirmation_detail: self.confirmation_detail.clone(),
            paired_account_block: self
                .paired_account_block
                .as_ref()
                .map(|p| Box::new(p.to_account_block_marshal())),
            data_is_null: self.data_is_null,
        }
    }

    pub fn to_ledger_block(&self) -> NomAccountBlock {
        self.block.copy()
    }

    pub fn compute_hash(&self) -> Hash {
        self.block.compute_hash()
    }

    /// Iterative, stack-safe JSON decoder matching Go's `AccountBlock.UnmarshalJSON`
    /// (O(N) time and O(1) Rust call stack across arbitrary descendant/paired depths).
    pub fn unmarshal_json(data: &[u8]) -> Result<Self, String> {
        let mut chain_frames: Vec<(
            NomAccountBlock,
            Option<Token>,
            Option<AccountBlockConfirmationDetail>,
        )> = Vec::new();
        let mut current: &[u8] = data;
        let mut depth = 0usize;

        loop {
            let trimmed = trim_json_ws(current);
            if trimmed == b"null" {
                if depth == 0 {
                    return Ok(Self::default());
                }
                break;
            }
            let nom_aux = NomAccountBlockMarshal::unmarshal_json(trimmed).map_err(|e| {
                if depth > 0 {
                    format!("paired block at depth {depth}: {e}")
                } else {
                    e.to_string()
                }
            })?;
            nom_aux.check().map_err(|e| {
                if depth > 0 {
                    format!("paired block at depth {depth}: {e}")
                } else {
                    e.to_string()
                }
            })?;
            let extras = scan_top_level_extra_fields(trimmed).map_err(|e| {
                if depth > 0 {
                    format!("paired block at depth {depth}: {e}")
                } else {
                    e
                }
            })?;
            let token_info = if let Some(tok_raw) = extras.token {
                let tok_trimmed = trim_json_ws(tok_raw);
                if tok_trimmed == b"null" {
                    None
                } else {
                    let tok_aux: TokenMarshal =
                        serde_json::from_slice(tok_trimmed).map_err(|e| {
                            if depth > 0 {
                                format!("paired block at depth {depth}: {e}")
                            } else {
                                e.to_string()
                            }
                        })?;
                    tok_aux.check().map_err(|e| {
                        if depth > 0 {
                            format!("paired block at depth {depth}: {e}")
                        } else {
                            e
                        }
                    })?;
                    Some(tok_aux.from_token_marshal())
                }
            } else {
                None
            };
            let confirmation_detail = if let Some(cd_raw) = extras.confirmation_detail {
                let cd_trimmed = trim_json_ws(cd_raw);
                if cd_trimmed == b"null" {
                    None
                } else {
                    let cd: AccountBlockConfirmationDetail = serde_json::from_slice(cd_trimmed)
                        .map_err(|e| {
                            if depth > 0 {
                                format!("paired block at depth {depth}: {e}")
                            } else {
                                e.to_string()
                            }
                        })?;
                    Some(cd)
                }
            } else {
                None
            };

            let nom_block = nom_aux.from_nom_marshal_json();
            chain_frames.push((nom_block, token_info, confirmation_detail));

            match extras.paired_account_block {
                Some(next_raw) if trim_json_ws(next_raw) != b"null" => {
                    current = next_raw;
                    depth += 1;
                }
                _ => break,
            }
        }

        let mut paired: Option<Box<AccountBlock>> = None;
        for (block, token_info, confirmation_detail) in chain_frames.into_iter().rev() {
            paired = Some(Box::new(AccountBlock {
                block,
                token_info,
                confirmation_detail,
                paired_account_block: paired,
                data_is_null: false,
            }));
        }
        Ok(*paired.unwrap_or_default())
    }
}

struct TopLevelExtras<'a> {
    token: Option<&'a [u8]>,
    confirmation_detail: Option<&'a [u8]>,
    paired_account_block: Option<&'a [u8]>,
}

fn trim_json_ws(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

/// Scans only the top-level keys of a JSON object in O(N) time and O(1) stack to extract
/// raw slices for `"token"`, `"confirmationDetail"`, and `"pairedAccountBlock"`.
fn scan_top_level_extra_fields(data: &[u8]) -> Result<TopLevelExtras<'_>, String> {
    let mut extras = TopLevelExtras {
        token: None,
        confirmation_detail: None,
        paired_account_block: None,
    };
    let mut i = 0usize;
    let len = data.len();
    let skip_ws = |idx: &mut usize| {
        while *idx < len && matches!(data[*idx], b' ' | b'\t' | b'\n' | b'\r') {
            *idx += 1;
        }
    };
    let scan_string = |idx: &mut usize| -> Result<(usize, usize), String> {
        if *idx >= len || data[*idx] != b'"' {
            return Err("expected JSON string".to_owned());
        }
        let start = *idx;
        *idx += 1;
        while *idx < len {
            match data[*idx] {
                b'\\' => *idx += 2,
                b'"' => {
                    *idx += 1;
                    return Ok((start, *idx));
                }
                _ => *idx += 1,
            }
        }
        Err("unterminated JSON string".to_owned())
    };
    let scan_value = |idx: &mut usize| -> Result<(usize, usize), String> {
        skip_ws(idx);
        if *idx >= len {
            return Err("unexpected EOF in JSON value".to_owned());
        }
        let start = *idx;
        match data[*idx] {
            b'"' => {
                let (_, end) = scan_string(idx)?;
                Ok((start, end))
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                while *idx < len {
                    match data[*idx] {
                        b'"' => {
                            scan_string(idx)?;
                        }
                        b'{' | b'[' => {
                            depth += 1;
                            *idx += 1;
                        }
                        b'}' | b']' => {
                            depth = depth.saturating_sub(1);
                            *idx += 1;
                            if depth == 0 {
                                return Ok((start, *idx));
                            }
                        }
                        _ => *idx += 1,
                    }
                }
                Err("unterminated JSON container".to_owned())
            }
            _ => {
                while *idx < len
                    && !matches!(
                        data[*idx],
                        b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'
                    )
                {
                    *idx += 1;
                }
                Ok((start, *idx))
            }
        }
    };

    skip_ws(&mut i);
    if i >= len || data[i] != b'{' {
        return Ok(extras);
    }
    i += 1;
    loop {
        skip_ws(&mut i);
        if i >= len {
            return Err("unterminated JSON object".to_owned());
        }
        if data[i] == b'}' {
            break;
        }
        let (ks, ke) = scan_string(&mut i)?;
        let key_str: String = serde_json::from_slice(&data[ks..ke]).map_err(|e| e.to_string())?;
        skip_ws(&mut i);
        if i >= len || data[i] != b':' {
            return Err("expected ':' after object key".to_owned());
        }
        i += 1;
        let (vs, ve) = scan_value(&mut i)?;
        if key_str.eq_ignore_ascii_case("token") {
            extras.token = Some(&data[vs..ve]);
        } else if key_str.eq_ignore_ascii_case("confirmationDetail") {
            extras.confirmation_detail = Some(&data[vs..ve]);
        } else if key_str.eq_ignore_ascii_case("pairedAccountBlock") {
            extras.paired_account_block = Some(&data[vs..ve]);
        }
        skip_ws(&mut i);
        if i < len && data[i] == b',' {
            i += 1;
            continue;
        }
        if i < len && data[i] == b'}' {
            break;
        }
        return Err("expected ',' or '}' in JSON object".to_owned());
    }
    Ok(extras)
}

impl AccountBlockMarshal {
    pub fn check_deep(&self) -> Result<(), String> {
        let mut cur = Some(self);
        let mut depth = 0usize;
        while let Some(a) = cur {
            let mut err = a.block.check().err().map(|e| e.to_string());
            if err.is_none() {
                if let Some(ref tok) = a.token_info {
                    err = tok.check().err();
                }
            }
            if let Some(msg) = err {
                if depth > 0 {
                    return Err(format!("paired block at depth {depth}: {msg}"));
                }
                return Err(msg);
            }
            depth += 1;
            cur = a.paired_account_block.as_deref();
        }
        Ok(())
    }

    pub fn from_api_marshal_json(&self) -> AccountBlock {
        AccountBlock {
            block: self.block.from_nom_marshal_json(),
            token_info: self
                .token_info
                .as_ref()
                .map(TokenMarshal::from_token_marshal),
            confirmation_detail: self.confirmation_detail.clone(),
            paired_account_block: self
                .paired_account_block
                .as_ref()
                .map(|p| Box::new(p.from_api_marshal_json())),
            data_is_null: self.data_is_null,
        }
    }
}

impl Serialize for AccountBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_account_block_marshal().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AccountBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
        Self::unmarshal_json(raw.get().as_bytes()).map_err(serde::de::Error::custom)
    }
}

/// Account summary returned by `ledger.getAccountInfoByAddress`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub address: Address,
    #[serde(rename = "accountHeight")]
    pub account_height: u64,
    #[serde(rename = "balanceInfoMap")]
    pub balance_info_map: BTreeMap<ZenonTokenStandard, BalanceInfo>,
}

/// One entry of `AccountInfo.balanceInfoMap`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceInfo {
    pub token_info: Option<Token>,
    pub balance: WireInt,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BalanceInfoMarshal {
    #[serde(rename = "token", default)]
    pub token_info: Option<TokenMarshal>,
    #[serde(default)]
    pub balance: String,
}

impl BalanceInfo {
    pub fn to_balance_info_marshal(&self) -> BalanceInfoMarshal {
        BalanceInfoMarshal {
            token_info: self.token_info.as_ref().map(Token::to_token_marshal),
            balance: self.balance.to_string(),
        }
    }
}

impl Serialize for BalanceInfo {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_balance_info_marshal().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BalanceInfo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = BalanceInfoMarshal::deserialize(deserializer)?;
        Ok(Self {
            token_info: aux
                .token_info
                .as_ref()
                .map(TokenMarshal::from_token_marshal),
            balance: string_to_wire_int(&aux.balance),
        })
    }
}

/// Paginated list of account blocks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AccountBlockList {
    pub list: Vec<AccountBlock>,
    pub count: usize,
    pub more: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct AccountBlockListMarshal {
    #[serde(default)]
    list: Vec<Option<Box<serde_json::value::RawValue>>>,
    #[serde(default)]
    count: usize,
    #[serde(default)]
    more: bool,
}

impl Serialize for AccountBlockList {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            list: Vec<AccountBlockMarshal>,
            count: usize,
            more: bool,
            #[serde(skip)]
            _m: std::marker::PhantomData<&'a ()>,
        }
        let wire = Wire {
            list: self
                .list
                .iter()
                .map(AccountBlock::to_account_block_marshal)
                .collect(),
            count: self.count,
            more: self.more,
            _m: std::marker::PhantomData,
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AccountBlockList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = AccountBlockListMarshal::deserialize(deserializer)?;
        let mut list = Vec::with_capacity(aux.list.len());
        for (idx, item) in aux.list.into_iter().enumerate() {
            let Some(raw) = item else { continue };
            let block = AccountBlock::unmarshal_json(raw.get().as_bytes())
                .map_err(|e| serde::de::Error::custom(format!("list element {idx}: {e}")))?;
            list.push(block);
        }
        Ok(Self {
            list,
            count: aux.count,
            more: aux.more,
        })
    }
}

/// Paginated list of momentums.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MomentumList {
    pub list: Vec<Momentum>,
    pub count: usize,
}

/// Paginated list of detailed momentums (`more` omitted when `false` to preserve Go wire parity).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DetailedMomentumList {
    pub list: Vec<DetailedMomentum>,
    pub count: usize,
    #[serde(default, skip_serializing_if = "is_false")]
    pub more: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Converts an embedded-contract [`TokenInfo`] to the RPC wire [`Token`].
pub fn ledger_token_info_to_rpc(token_info: &TokenInfo) -> Token {
    Token {
        token_name: token_info.token_name.to_string_lossy().into_owned(),
        token_symbol: token_info.token_symbol.to_string_lossy().into_owned(),
        token_domain: token_info.token_domain.to_string_lossy().into_owned(),
        total_supply: WireInt::from_i512(token_info.total_supply),
        decimals: token_info.decimals,
        owner: token_info.owner,
        zenon_token_standard: token_info.token_standard,
        max_supply: WireInt::from_i512(token_info.max_supply),
        is_burnable: token_info.is_burnable,
        is_mintable: token_info.is_mintable,
        is_utility: token_info.is_utility,
    }
}

/// Converts a slice of embedded-contract [`TokenInfo`] values to RPC [`Token`] values.
pub fn ledger_token_infos_to_rpc(list: &[TokenInfo]) -> Vec<Token> {
    list.iter().map(ledger_token_info_to_rpc).collect()
}

pub fn ledger_momentum_to_rpc(m: NomMomentum) -> Momentum {
    let producer = m.producer();
    Momentum { inner: m, producer }
}

pub fn ledger_momentums_to_rpc(list: Vec<NomMomentum>) -> Vec<Momentum> {
    list.into_iter().map(ledger_momentum_to_rpc).collect()
}

fn prefetch_token(store: &dyn LedgerReads, block: &mut AccountBlock) -> Result<(), RpcCallError> {
    if block.block.token_standard != ZenonTokenStandard::ZERO {
        let tok = store
            .get_token_info_by_ts(block.block.token_standard)
            .map_err(RpcCallError::from_display)?;
        block.token_info = Some(ledger_token_info_to_rpc(&tok));
    }
    Ok(())
}

fn add_confirmation_info(
    store: &dyn LedgerReads,
    block: &mut AccountBlock,
) -> Result<(), RpcCallError> {
    let frontier = store
        .get_frontier_momentum()
        .map_err(RpcCallError::from_display)?;
    let confirmation_height = store
        .get_block_confirmation_height(block.block.hash)
        .map_err(RpcCallError::from_display)?;
    let confirmed_block = if confirmation_height > 0 {
        store
            .get_momentum_by_height(confirmation_height)
            .map_err(RpcCallError::from_display)?
    } else {
        None
    };
    if let (Some(confirmed), Some(frontier)) = (confirmed_block, frontier) {
        if confirmed.height <= frontier.height {
            block.confirmation_detail = Some(AccountBlockConfirmationDetail {
                num_confirmations: frontier.height - confirmed.height + 1,
                momentum_height: confirmed.height,
                momentum_hash: confirmed.hash,
                momentum_timestamp: confirmed.timestamp_unix as i64,
            });
        }
    }
    Ok(())
}

fn prefetch_paired(
    chain: &Arc<Chain>,
    store: &dyn LedgerReads,
    block: &mut AccountBlock,
) -> Result<(), RpcCallError> {
    if block.block.block_type == BLOCK_TYPE_GENESIS_RECEIVE {
        let genesis = chain.get_genesis_momentum();
        let frontier = store.get_frontier_momentum().ok().flatten();
        let num_conf = frontier
            .as_ref()
            .map(|f| f.height.saturating_sub(genesis.height) + 1)
            .unwrap_or(1);
        let synthetic = NomAccountBlock {
            block_type: BLOCK_TYPE_CONTRACT_SEND,
            amount: WireInt::ZERO,
            ..Default::default()
        };
        block.paired_account_block = Some(Box::new(AccountBlock {
            block: synthetic,
            token_info: None,
            confirmation_detail: Some(AccountBlockConfirmationDetail {
                num_confirmations: num_conf,
                momentum_height: genesis.height,
                momentum_hash: genesis.hash,
                momentum_timestamp: genesis.timestamp_unix as i64,
            }),
            paired_account_block: None,
            data_is_null: true,
        }));
        return Ok(());
    }

    let paired = if is_send_block(block.block.block_type) {
        store
            .get_block_which_receives(block.block.hash)
            .map_err(RpcCallError::from_display)?
    } else {
        store
            .get_account_block_by_hash(block.block.from_block_hash)
            .map_err(RpcCallError::from_display)?
    };

    if let Some(paired_nom) = paired {
        let mut paired_rpc = AccountBlock {
            block: paired_nom.copy(),
            token_info: None,
            confirmation_detail: None,
            paired_account_block: None,
            data_is_null: false,
        };
        prefetch_token(store, &mut paired_rpc)?;
        add_confirmation_info(store, &mut paired_rpc)?;
        block.paired_account_block = Some(Box::new(paired_rpc));
    }
    Ok(())
}

pub fn ledger_account_block_to_rpc_with_store(
    chain: &Arc<Chain>,
    store: &dyn LedgerReads,
    l_ab: &NomAccountBlock,
) -> Result<AccountBlock, RpcCallError> {
    let mut rpc_block = AccountBlock {
        block: l_ab.copy(),
        token_info: None,
        confirmation_detail: None,
        paired_account_block: None,
        data_is_null: false,
    };
    prefetch_paired(chain, store, &mut rpc_block)?;
    prefetch_token(store, &mut rpc_block)?;
    add_confirmation_info(store, &mut rpc_block)?;
    Ok(rpc_block)
}

pub fn ledger_account_block_to_rpc(
    chain: &Arc<Chain>,
    l_ab: &NomAccountBlock,
) -> Result<AccountBlock, RpcCallError> {
    let store = chain
        .get_frontier_momentum_store()
        .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
    ledger_account_block_to_rpc_with_store(chain, &store, l_ab)
}

pub fn ledger_account_blocks_to_rpc_with_store(
    chain: &Arc<Chain>,
    store: &dyn LedgerReads,
    list: &[NomAccountBlock],
) -> Result<Vec<AccountBlock>, RpcCallError> {
    let mut blocks = Vec::with_capacity(list.len());
    for block in list {
        blocks.push(ledger_account_block_to_rpc_with_store(chain, store, block)?);
    }
    Ok(blocks)
}

pub fn ledger_account_blocks_to_rpc(
    chain: &Arc<Chain>,
    list: &[NomAccountBlock],
) -> Result<Vec<AccountBlock>, RpcCallError> {
    let store = chain
        .get_frontier_momentum_store()
        .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
    ledger_account_blocks_to_rpc_with_store(chain, &store, list)
}

/// Builds a byte-budgeted [`DetailedMomentumList`] starting at `height`, reading one
/// momentum and one account block at a time (1:1 port of Go `detailedMomentumsByHeight`).
pub fn detailed_momentums_by_height(
    chain: &Arc<Chain>,
    height: u64,
    count: u64,
    byte_budget: usize,
) -> Result<DetailedMomentumList, RpcCallError> {
    let store = chain
        .get_frontier_momentum_store()
        .ok_or_else(|| RpcCallError::default_code("frontier momentum store is unavailable"))?;
    detailed_momentums_by_height_with(chain, &store, height, count, byte_budget)
}

/// [`detailed_momentums_by_height`] over explicit store reads.
pub fn detailed_momentums_by_height_with(
    chain: &Arc<Chain>,
    store: &dyn LedgerReads,
    height: u64,
    count: u64,
    byte_budget: usize,
) -> Result<DetailedMomentumList, RpcCallError> {
    let frontier = store
        .get_frontier_momentum()
        .map_err(RpcCallError::from_display)?
        .ok_or_else(|| RpcCallError::default_code("frontier momentum is missing"))?;

    let mut ans = DetailedMomentumList {
        count: frontier.height as usize,
        list: Vec::new(),
        more: false,
    };
    let mut size = "[]".len();

    for i in 0..count {
        let Some(target_h) = height.checked_add(i) else {
            break;
        };
        let momentums = store
            .get_momentums_by_height(target_h, true, 1)
            .map_err(RpcCallError::from_display)?;
        let Some(nom_m) = momentums.into_iter().next() else {
            break;
        };
        let rpc_m = ledger_momentum_to_rpc(nom_m);
        let separator = if ans.list.is_empty() { 0 } else { 1 };
        let remaining = byte_budget.saturating_sub(size + separator);
        match detailed_momentum_within(chain, store, rpc_m, remaining)? {
            None => {
                if ans.list.is_empty() {
                    return Err(err_detailed_momentum_too_large().into());
                }
                ans.more = true;
                break;
            }
            Some((detailed, encoded_size)) => {
                ans.list.push(detailed);
                size += separator + encoded_size;
            }
        }
    }

    Ok(ans)
}

fn detailed_momentum_within(
    chain: &Arc<Chain>,
    store: &dyn LedgerReads,
    momentum: Momentum,
    limit: usize,
) -> Result<Option<(DetailedMomentum, usize)>, RpcCallError> {
    let shell = serde_json::to_vec(&DetailedMomentum {
        momentum: momentum.clone(),
        account_blocks: Vec::new(),
    })?;
    let mut size = shell.len();
    if size > limit {
        return Ok(None);
    }

    let mut account_blocks = Vec::with_capacity(momentum.inner.content.0.len());
    for header in &momentum.inner.content.0 {
        let block = store.get_account_block(*header).map_err(|e| {
            RpcCallError::default_code(format!(
                "error while prefetching account-blocks for insert-momentum event. {e}"
            ))
        })?;
        let Some(block) = block else {
            continue;
        };
        let rpc_block = ledger_account_block_to_rpc_with_store(chain, store, &block)?;
        let encoded = serde_json::to_vec(&rpc_block)?;
        size += encoded.len();
        if !account_blocks.is_empty() {
            size += 1; // comma
        }
        if size > limit {
            return Ok(None);
        }
        account_blocks.push(rpc_block);
    }

    Ok(Some((
        DetailedMomentum {
            momentum,
            account_blocks,
        },
        size,
    )))
}
