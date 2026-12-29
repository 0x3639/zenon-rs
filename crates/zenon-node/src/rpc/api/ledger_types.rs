//! JSON-RPC wire types for the `"ledger"` namespace (`rpc/api/ledger_types.go`).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_abi::abi::GoString;
use zenon_abi::definition::TokenInfo;
use zenon_chain::momentum::MomentumStore;
use zenon_chain::ChainError;
use zenon_common::bytes::string_to_wire_int;
use zenon_common::math::WireInt;
use zenon_common::storage::KvRead;
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};
use zenon_nom::{
    is_send_block, AccountBlock as NomAccountBlock, AccountBlockMarshal as NomAccountBlockMarshal,
    DetailedMomentum as NomDetailedMomentum, Momentum as NomMomentum,
    MomentumHeader as NomMomentumHeader, NullDataAccountBlock, BLOCK_TYPE_CONTRACT_SEND,
    BLOCK_TYPE_GENESIS_RECEIVE, MAX_AMOUNT_DIGITS,
};

use crate::rpc::api::errors::err_detailed_momentum_too_large;
use crate::rpc::api::oversized::OversizedMomentums;
use crate::rpc::api::utils::newest_page;
use crate::rpc::server::{GoLenCounter, RpcCallError, RpcContext};

/// How deep the paired blocks of an answer may be nested. A node nests one.
pub(crate) const MAX_PAIRED_DEPTH: usize = 16;

/// Momentum-store reads behind the ledger RPC wire conversions (implemented by every
/// [`MomentumStore`]; unit tests decorate it to observe which reads a call performs).
pub trait LedgerReads {
    fn get_frontier_identifier(&self) -> Result<HashHeight, ChainError>;
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError>;
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError>;
    fn get_momentum_header_by_height(
        &self,
        height: u64,
    ) -> Result<Option<NomMomentumHeader>, ChainError>;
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
    fn get_frontier_identifier(&self) -> Result<HashHeight, ChainError> {
        MomentumStore::get_frontier_identifier(self)
    }
    fn get_momentum_header_by_height(
        &self,
        height: u64,
    ) -> Result<Option<NomMomentumHeader>, ChainError> {
        MomentumStore::get_momentum_header_by_height(self, height)
    }
    fn get_frontier_momentum(&self) -> Result<Option<NomMomentum>, ChainError> {
        MomentumStore::get_frontier_momentum(self)
    }
    fn get_momentum_by_height(&self, height: u64) -> Result<Option<NomMomentum>, ChainError> {
        MomentumStore::get_momentum_by_height(self, height)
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
    pub token_name: GoString,
    pub token_symbol: GoString,
    pub token_domain: GoString,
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
    pub token_name: GoString,
    #[serde(rename = "symbol", default)]
    pub token_symbol: GoString,
    #[serde(rename = "domain", default)]
    pub token_domain: GoString,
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
        struct Wire<'a, B: Serialize> {
            #[serde(flatten)]
            block: B,
            #[serde(rename = "token")]
            token_info: &'a Option<TokenMarshal>,
            #[serde(rename = "confirmationDetail")]
            confirmation_detail: &'a Option<AccountBlockConfirmationDetail>,
            #[serde(rename = "pairedAccountBlock")]
            paired_account_block: &'a Option<Box<AccountBlockMarshal>>,
        }
        fn write<S: Serializer>(
            ab: &AccountBlockMarshal,
            block: impl Serialize,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            Wire {
                block,
                token_info: &ab.token_info,
                confirmation_detail: &ab.confirmation_detail,
                paired_account_block: &ab.paired_account_block,
            }
            .serialize(serializer)
        }
        if self.data_is_null {
            write(self, NullDataAccountBlock(&self.block), serializer)
        } else {
            write(self, &self.block, serializer)
        }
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

    /// Iterative, stack-safe JSON decoder for what a node answers. Each paired block reads all that
    /// is nested in it once more, so [`MAX_PAIRED_DEPTH`] keeps the time linear.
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
                    if depth > MAX_PAIRED_DEPTH {
                        return Err(format!(
                            "paired block at depth {depth}: too many paired blocks"
                        ));
                    }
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
    #[serde(rename = "balanceInfoMap", serialize_with = "ordered_by_token_text")]
    pub balance_info_map: BTreeMap<ZenonTokenStandard, BalanceInfo>,
}

/// Go orders the keys of an encoded map by their text; a token standard's bech32 text
/// does not sort like its bytes.
fn ordered_by_token_text<S: Serializer>(
    map: &BTreeMap<ZenonTokenStandard, BalanceInfo>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let by_text: BTreeMap<String, &BalanceInfo> = map
        .iter()
        .map(|(zts, info)| (zts.to_string(), info))
        .collect();
    by_text.serialize(serializer)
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
        token_name: token_info.token_name.clone(),
        token_symbol: token_info.token_symbol.clone(),
        token_domain: token_info.token_domain.clone(),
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

/// Enriches the account blocks of one RPC call with their token, confirmation and paired block
/// (go-zenon-v1 `accountBlockFormatCache`).
///
/// Tokens and confirming momentums are looked up once per call, and a momentum is read without
/// its content: blocks of one page mostly share both, and one momentum may list thousands of
/// blocks. As in go-zenon-v1, a lookup that fails leaves the member `null`.
pub struct BlockFormatter<'a> {
    store: &'a dyn LedgerReads,
    frontier_height: u64,
    tokens: HashMap<ZenonTokenStandard, Option<Token>>,
    confirmations: HashMap<u64, Option<AccountBlockConfirmationDetail>>,
}

impl<'a> BlockFormatter<'a> {
    #[must_use]
    pub fn new(store: &'a dyn LedgerReads) -> Self {
        Self {
            store,
            frontier_height: store.get_frontier_identifier().map_or(0, |id| id.height),
            tokens: HashMap::new(),
            confirmations: HashMap::new(),
        }
    }

    fn token(&mut self, zts: ZenonTokenStandard) -> Option<Token> {
        if zts == ZenonTokenStandard::ZERO {
            return None;
        }
        let store = self.store;
        self.tokens
            .entry(zts)
            .or_insert_with(|| {
                let info = store.get_token_info_by_ts(zts).ok()?;
                Some(ledger_token_info_to_rpc(&info))
            })
            .clone()
    }

    /// Confirmation detail of the blocks confirmed by the momentum `header` identifies.
    fn confirmation_by(
        &mut self,
        header: &NomMomentumHeader,
    ) -> Option<AccountBlockConfirmationDetail> {
        if header.height == 0 {
            return None;
        }
        let frontier_height = self.frontier_height;
        self.confirmations
            .entry(header.height)
            .or_insert_with(|| {
                Some(AccountBlockConfirmationDetail {
                    num_confirmations: frontier_height.saturating_sub(header.height) + 1,
                    momentum_height: header.height,
                    momentum_hash: header.hash,
                    momentum_timestamp: header.timestamp_unix as i64,
                })
            })
            .clone()
    }

    fn confirmation_at(&mut self, height: u64) -> Option<AccountBlockConfirmationDetail> {
        if height == 0 {
            return None;
        }
        if let Some(known) = self.confirmations.get(&height) {
            return known.clone();
        }
        match self.store.get_momentum_header_by_height(height) {
            Ok(Some(header)) => self.confirmation_by(&header),
            _ => {
                self.confirmations.insert(height, None);
                None
            }
        }
    }

    /// Stands in for the send block a genesis receive block does not have.
    fn genesis_paired_block(&mut self) -> AccountBlock {
        AccountBlock {
            block: NomAccountBlock {
                block_type: BLOCK_TYPE_CONTRACT_SEND,
                amount: WireInt::ZERO,
                ..Default::default()
            },
            confirmation_detail: self.confirmation_at(1),
            data_is_null: true,
            ..Default::default()
        }
    }

    fn paired_block(&mut self, block: &NomAccountBlock) -> Option<AccountBlock> {
        if block.block_type == BLOCK_TYPE_GENESIS_RECEIVE {
            return Some(self.genesis_paired_block());
        }
        let paired = if block.from_block_hash != Hash::ZERO {
            self.store.get_account_block_by_hash(block.from_block_hash)
        } else if is_send_block(block.block_type) {
            self.store.get_block_which_receives(block.hash)
        } else {
            return None;
        };
        Some(self.enrich(&paired.ok()??, None))
    }

    /// Wire form of `block` alone, without its paired block. A `confirmation` that the caller
    /// already knows is not looked up.
    pub(crate) fn enrich(
        &mut self,
        block: &NomAccountBlock,
        confirmation: Option<AccountBlockConfirmationDetail>,
    ) -> AccountBlock {
        let confirmation_detail = confirmation.or_else(|| {
            let height = self.store.get_block_confirmation_height(block.hash).ok()?;
            self.confirmation_at(height)
        });
        AccountBlock {
            block: block.copy(),
            token_info: self.token(block.token_standard),
            confirmation_detail,
            paired_account_block: None,
            data_is_null: false,
        }
    }

    /// Wire form of `block`, with its paired block.
    pub fn format(&mut self, block: &NomAccountBlock) -> AccountBlock {
        self.format_confirmed(block, None)
    }

    /// [`Self::format`] for a block whose `confirmation` the caller already knows.
    fn format_confirmed(
        &mut self,
        block: &NomAccountBlock,
        confirmation: Option<AccountBlockConfirmationDetail>,
    ) -> AccountBlock {
        let mut out = self.enrich(block, confirmation);
        out.paired_account_block = self.paired_block(block).map(Box::new);
        out
    }
}

/// Wire form of `blocks`, read at one frontier. Stops when the call of `ctx` ends.
pub fn ledger_account_blocks_to_rpc(
    ctx: &RpcContext,
    store: &dyn LedgerReads,
    blocks: &[NomAccountBlock],
) -> Result<Vec<AccountBlock>, RpcCallError> {
    let mut formatter = BlockFormatter::new(store);
    let mut list = Vec::with_capacity(blocks.len());
    for block in blocks {
        ctx.check()?;
        list.push(formatter.format(block));
    }
    Ok(list)
}

/// `count` momentums from `height` on.
pub(crate) fn momentums_by_height(
    ctx: &RpcContext,
    store: &dyn LedgerReads,
    height: u64,
    count: u64,
) -> Result<MomentumList, RpcCallError> {
    momentum_list(ctx, store, |total| (height..=total).take(count as usize))
}

/// One page of momentums, the newest first.
pub(crate) fn momentums_by_page(
    ctx: &RpcContext,
    store: &dyn LedgerReads,
    index: u32,
    size: u32,
) -> Result<MomentumList, RpcCallError> {
    momentum_list(ctx, store, |total| newest_page(total, index, size).rev())
}

/// The momentums at the heights that `select` picks below the frontier, up to the first one that
/// the store has lost.
fn momentum_list<H: Iterator<Item = u64>>(
    ctx: &RpcContext,
    store: &dyn LedgerReads,
    select: impl FnOnce(u64) -> H,
) -> Result<MomentumList, RpcCallError> {
    let frontier = store
        .get_frontier_identifier()
        .map_err(RpcCallError::from_display)?;
    let mut list = Vec::new();
    for height in select(frontier.height) {
        ctx.check()?;
        let momentum = store.get_momentum_by_height(height);
        let Some(momentum) = momentum.map_err(RpcCallError::from_display)? else {
            break;
        };
        list.push(ledger_momentum_to_rpc(momentum));
    }
    Ok(MomentumList {
        list,
        count: frontier.height as usize,
    })
}

/// Bytes reserved for `{"list":[],"count":...,"more":true}` in the byte budget.
pub const DETAILED_MOMENTUMS_ENVELOPE_BYTES: usize = 64;

/// Builds a byte-budgeted [`DetailedMomentumList`] starting at `height`, reading one momentum
/// and one account block at a time (go-zenon-v1 `getDetailedMomentumsByHeight`).
pub fn detailed_momentums_by_height(
    ctx: &RpcContext,
    store: &dyn LedgerReads,
    oversized: &OversizedMomentums<(DetailedMomentum, usize)>,
    height: u64,
    count: u64,
    byte_budget: usize,
) -> Result<DetailedMomentumList, RpcCallError> {
    let mut formatter = BlockFormatter::new(store);
    let frontier = store
        .get_frontier_identifier()
        .map_err(RpcCallError::from_display)?;

    let mut ans = DetailedMomentumList {
        count: frontier.height as usize,
        list: Vec::new(),
        more: false,
    };
    let mut used = DETAILED_MOMENTUMS_ENVELOPE_BYTES;

    for i in 0..count {
        let Some(target) = height.checked_add(i).filter(|h| *h <= frontier.height) else {
            break;
        };
        ctx.check()?;
        let Some(momentum) = store
            .get_momentum_by_height(target)
            .map_err(RpcCallError::from_display)?
        else {
            break;
        };
        let scanned = oversized.scan(ctx, momentum.identifier(), frontier, || {
            detailed_momentum_within(
                ctx,
                &mut formatter,
                momentum,
                byte_budget.saturating_sub(DETAILED_MOMENTUMS_ENVELOPE_BYTES),
            )
        })?;
        let Some((detailed, encoded_len)) = scanned else {
            if ans.list.is_empty() {
                return Err(err_detailed_momentum_too_large().into());
            }
            ans.more = true;
            break;
        };
        let comma = usize::from(!ans.list.is_empty());
        if used + comma + encoded_len > byte_budget {
            ans.more = true;
            break;
        }
        used += comma + encoded_len;
        ans.list.push(detailed);
    }

    Ok(ans)
}

/// Reads the blocks `momentum` confirms, giving up with `None` at the first one that takes its
/// encoding past `limit` bytes.
fn detailed_momentum_within(
    ctx: &RpcContext,
    formatter: &mut BlockFormatter<'_>,
    momentum: NomMomentum,
    limit: usize,
) -> Result<Option<(DetailedMomentum, usize)>, RpcCallError> {
    ctx.check()?;
    // The blocks were all confirmed by this momentum, so none needs its own lookup.
    let confirmation = formatter.confirmation_by(&NomMomentumHeader {
        hash: momentum.hash,
        previous_hash: momentum.previous_hash,
        height: momentum.height,
        timestamp_unix: momentum.timestamp_unix,
    });
    let mut detailed = DetailedMomentum {
        account_blocks: Vec::new(),
        momentum: ledger_momentum_to_rpc(momentum),
    };
    let mut size = encoded_len(&detailed)?;
    if size > limit {
        return Ok(None);
    }

    for header in &detailed.momentum.inner.content.0 {
        ctx.check()?;
        let block = formatter
            .store
            .get_account_block(*header)
            .map_err(RpcCallError::from_display)?
            .ok_or_else(|| {
                RpcCallError::default_code(format!(
                    "rpc: missing confirmed account block {}@{} ({})",
                    header.address, header.hash_height.height, header.hash_height.hash
                ))
            })?;
        let block = formatter.format_confirmed(&block, confirmation.clone());
        size += encoded_len(&block)? + usize::from(!detailed.account_blocks.is_empty());
        if size > limit {
            return Ok(None);
        }
        detailed.account_blocks.push(block);
    }

    Ok(Some((detailed, size)))
}

/// Length of `value` as encoded in a response, without building the text.
fn encoded_len(value: &impl Serialize) -> Result<usize, RpcCallError> {
    let mut counter = GoLenCounter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}
