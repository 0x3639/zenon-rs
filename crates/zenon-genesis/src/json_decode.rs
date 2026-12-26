//! Genesis JSON parsing: port of go-zenon-v1 `ParseGenesisJSON` (`internal/genesis/config.go`).
//!
//! go-zenon-v1 mixes three readers with different rules, and which of them reads a value decides
//! both what is accepted and how a mistake is reported:
//!
//! - `jsonx.CheckDepth` checks the syntax and the nesting of the whole document first, so nothing
//!   after it can meet malformed JSON.
//! - `encoding/json` (Go 1.26) fills plain structs. A value of the wrong type is remembered and
//!   decoding goes on, a repeated key merges into what is there, and keys match with Unicode case
//!   folding ([`Unmarshal`]).
//! - `UnmarshalJSON` methods read some types on their own. They start from an empty value, and
//!   their errors stop the decoder that called them. The ones built on `jsonx.IterObject` match
//!   keys with ASCII case folding only ([`for_each_member`]).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use zenon_abi::definition::{DelegationInfo, LegacyPillarEntry, PlasmaVariables, Spork};
use zenon_common::go_fmt::go_quote;
use zenon_common::go_json::{
    match_go_field, scan_one_json_value, GoJsonError, GoSliceBuf, JsonCursor, MAX_AMOUNT_DIGITS,
};
use zenon_common::math::U256;
use zenon_common::types::{Address, Hash, TypeError, ZenonTokenStandard};

use crate::config::{
    GenesisBlockConfig, GenesisBlocksConfig, GenesisConfig, GenesisFusionInfo, GenesisPillarInfo,
    GenesisSwapAssets, GenesisTokenInfo, PillarContractConfig, PlasmaContractConfig, SporkConfig,
    SwapContractConfig, TokenContractConfig,
};
use crate::errors::{GenesisError, GenesisErrorKind};

/// go-zenon-v1 `maxGenesisJSONDepth`.
const MAX_DEPTH: usize = 64;

/// Parses one genesis document (`genesis.ParseGenesisJSON`).
pub(crate) fn parse_genesis_json(data: &[u8]) -> Result<GenesisConfig, GenesisError> {
    let fail = |err: JsonError| GenesisError::with(GenesisErrorKind::InvalidGenesisJson, err);
    let value = check_syntax(data).map_err(fail)?;
    if value.first() != Some(&b'{') {
        return Err(fail("expected top-level JSON object".into()));
    }
    genesis_config(value).map_err(fail)
}

/// `jsonx.CheckDepth`: exactly one well-formed value, at most [`MAX_DEPTH`] deep. Returns it
/// without the surrounding whitespace. The first problem in document order is reported.
fn check_syntax(data: &[u8]) -> Result<&[u8], JsonError> {
    let too_deep = first_too_deep(data);
    match scan_one_json_value(&data[..too_deep.unwrap_or(data.len())]) {
        Ok(value) => {
            let start = data.len() - data.trim_ascii_start().len();
            let mut rest = JsonCursor::new(&data[start + value.len()..]);
            // A number with a leading zero ends early, on its second digit.
            if rest.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(JsonError::syntax());
            }
            rest.skip_ws();
            match rest.peek() {
                Some(_) => Err("jsonx: trailing tokens after top-level JSON value".into()),
                None => Ok(value),
            }
        }
        Err(GoJsonError::Eof | GoJsonError::UnexpectedEof(_)) if too_deep.is_some() => {
            Err("jsonx: maximum JSON nesting depth exceeded".into())
        }
        Err(_) => Err(JsonError::syntax()),
    }
}

/// Offset of the first bracket that opens level [`MAX_DEPTH`] + 1.
fn first_too_deep(data: &[u8]) -> Option<usize> {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for (i, &b) in data.iter().enumerate() {
        if in_string {
            in_string = escaped || b != b'"';
            escaped = !escaped && b == b'\\';
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' if depth == MAX_DEPTH => return Some(i),
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

// ============================================================================
// Go decoder rules
// ============================================================================

/// An error on its way up through the Go decoders.
enum JsonError {
    /// `*json.UnmarshalTypeError`: every `encoding/json` decoder it passes adds where it was.
    Type {
        value: String,
        target: &'static str,
        /// Struct type name (empty for an anonymous one) and dotted key path.
        field: Option<(&'static str, String)>,
    },
    Other(String),
}

type Decoded = Result<(), JsonError>;

impl JsonError {
    fn syntax() -> Self {
        "jsonx: invalid JSON syntax".into()
    }

    /// `ErrInvalidGenesisJSON`, which [`parse_genesis_json`] then wraps a second time, as Go does.
    fn invalid(detail: impl fmt::Display) -> Self {
        Self::Other(format!("genesis: invalid genesis JSON: {detail}"))
    }
}

impl From<&str> for JsonError {
    fn from(text: &str) -> Self {
        Self::Other(text.to_owned())
    }
}

/// Only for scanner errors, which [`check_syntax`] has ruled out for the decoders.
impl From<GoJsonError> for JsonError {
    fn from(_: GoJsonError) -> Self {
        Self::syntax()
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Type {
                value,
                target,
                field: Some((name, path)),
            } => write!(
                f,
                "json: cannot unmarshal {value} into Go struct field {name}.{path} of type {target}"
            ),
            Self::Type { value, target, .. } => write!(
                f,
                "json: cannot unmarshal {value} into Go value of type {target}"
            ),
            Self::Other(text) => f.write_str(text),
        }
    }
}

/// Calls `f` with each value of the array, or each key and value of the object, in `raw`.
fn for_each_member<'a>(raw: &'a [u8], mut f: impl FnMut(&str, &'a [u8]) -> Decoded) -> Decoded {
    let mut cursor = JsonCursor::new(raw);
    let is_object = cursor.peek() == Some(b'{');
    cursor.advance();
    cursor.skip_ws();
    while !matches!(cursor.peek(), Some(b'}' | b']')) {
        let mut key = String::new();
        if is_object {
            key = cursor.parse_string()?;
            cursor.skip_ws();
            cursor.expect_byte(b':')?;
            cursor.skip_ws();
        }
        let start = cursor.pos();
        cursor.skip_value()?;
        f(&key, &raw[start..cursor.pos()])?;
        cursor.skip_ws();
        if cursor.peek() == Some(b',') {
            cursor.advance();
            cursor.skip_ws();
        }
    }
    Ok(())
}

/// `jsonx.IterObject`.
fn iter_object<'a>(raw: &'a [u8], f: impl FnMut(&str, &'a [u8]) -> Decoded) -> Decoded {
    if raw.first() != Some(&b'{') {
        return Err("jsonx: expected JSON object".into());
    }
    for_each_member(raw, f)
}

/// A Go `[]*T`, where `None` is the nil slice.
type Slice<T> = Option<GoSliceBuf<T>>;

fn into_vec<T>(slice: Slice<T>) -> Vec<Option<T>> {
    slice.map(GoSliceBuf::into_vec).unwrap_or_default()
}

/// State of one Go `json.Unmarshal` call.
#[derive(Default)]
struct Unmarshal {
    struct_name: Option<&'static str>,
    path: Vec<&'static str>,
    /// First value of the wrong type, reported if nothing stops decoding before the end.
    saved: Option<JsonError>,
}

impl Unmarshal {
    /// `json.Unmarshal(raw, dst)`, with `decode` for the type of `dst`.
    fn run<'a, T>(
        raw: &'a [u8],
        dst: &mut T,
        decode: impl FnOnce(&mut Self, &'a [u8], &mut T) -> Decoded,
    ) -> Decoded {
        let mut d = Self::default();
        decode(&mut d, raw, dst).map_err(|err| d.add_context(err))?;
        d.saved.map_or(Ok(()), Err)
    }

    fn add_context(&self, err: JsonError) -> JsonError {
        match (err, self.struct_name) {
            (
                JsonError::Type {
                    value,
                    target,
                    field,
                },
                Some(name),
            ) => {
                let mut path = self.path.join(".");
                if let Some((_, inner)) = field {
                    path = format!("{path}.{inner}");
                }
                JsonError::Type {
                    value,
                    target,
                    field: Some((name, path)),
                }
            }
            (err, _) => err,
        }
    }

    fn save_type_error(&mut self, value: String, target: &'static str) {
        if self.saved.is_none() {
            self.saved = Some(self.add_context(JsonError::Type {
                value,
                target,
                field: None,
            }));
        }
    }

    /// Records that `raw` cannot be a `target`; `null` never is a mistake.
    fn mismatch(&mut self, raw: &[u8], target: &'static str) -> Decoded {
        let value = match raw.first() {
            Some(b'n') => return Ok(()),
            Some(b'"') => "string",
            Some(b't' | b'f') => "bool",
            Some(b'[') => "array",
            Some(b'{') => "object",
            _ => "number",
        };
        self.save_type_error(value.to_owned(), target);
        Ok(())
    }

    fn integer<T: FromStr>(&mut self, raw: &[u8], dst: &mut T, target: &'static str) -> Decoded {
        if !matches!(raw.first(), Some(b'-' | b'0'..=b'9')) {
            return self.mismatch(raw, target);
        }
        let digits = String::from_utf8_lossy(raw);
        match digits.parse() {
            Ok(value) => *dst = value,
            Err(_) => self.save_type_error(format!("number {digits}"), target),
        }
        Ok(())
    }

    fn string(&mut self, raw: &[u8], dst: &mut impl From<String>) -> Decoded {
        if raw.first() != Some(&b'"') {
            return self.mismatch(raw, "string");
        }
        *dst = JsonCursor::new(raw).parse_string()?.into();
        Ok(())
    }

    fn boolean(&mut self, raw: &[u8], dst: &mut bool) -> Decoded {
        match raw {
            b"true" => *dst = true,
            b"false" => *dst = false,
            _ => return self.mismatch(raw, "bool"),
        }
        Ok(())
    }

    /// A struct with these `fields`. `name` is its type name, empty for an anonymous struct.
    fn fields<'a>(
        &mut self,
        raw: &'a [u8],
        name: &'static str,
        target: &'static str,
        fields: &[&'static str],
        mut decode: impl FnMut(&mut Self, &'static str, &'a [u8]) -> Decoded,
    ) -> Decoded {
        if raw.first() != Some(&b'{') {
            return self.mismatch(raw, target);
        }
        for_each_member(raw, |key, value| {
            let Some(index) = match_go_field(key, fields) else {
                return Ok(());
            };
            let outer = self.struct_name.replace(name);
            self.path.push(fields[index]);
            // After an error the position stays, for `add_context` in `run`.
            decode(self, fields[index], value)?;
            self.path.pop();
            self.struct_name = outer;
            Ok(())
        })
    }

    /// A `*T`: `null` clears it and anything else decodes into what it points to.
    fn pointer<T: Default>(
        &mut self,
        raw: &[u8],
        dst: &mut Option<T>,
        decode: impl FnOnce(&mut Self, &[u8], &mut T) -> Decoded,
    ) -> Decoded {
        if raw == b"null" {
            *dst = None;
            return Ok(());
        }
        decode(self, raw, dst.get_or_insert_with(T::default))
    }

    /// A `[]*T`, decoded over the elements an earlier occurrence of the key left behind.
    fn slice<T: Default>(
        &mut self,
        raw: &[u8],
        dst: &mut Slice<T>,
        target: &'static str,
        mut decode: impl FnMut(&mut Self, &[u8], &mut T) -> Decoded,
    ) -> Decoded {
        match raw.first() {
            Some(b'n') => *dst = None,
            Some(b'[') => {
                let slice = dst.get_or_insert_with(GoSliceBuf::default);
                let mut len = 0;
                for_each_member(raw, |_, value| {
                    let slot = slice.slot_mut(len);
                    len += 1;
                    self.pointer(value, slot, &mut decode)
                })?;
                slice.set_len(len);
                if len == 0 {
                    slice.clear();
                }
            }
            _ => return self.mismatch(raw, target),
        }
        Ok(())
    }
}

/// Adapts the `UnmarshalJSON` method of a type that is replaced as a whole.
fn replace<T>(
    parse: fn(&[u8]) -> Result<T, JsonError>,
) -> impl Fn(&mut Unmarshal, &[u8], &mut T) -> Decoded {
    move |_, raw, dst| {
        *dst = parse(raw)?;
        Ok(())
    }
}

// ============================================================================
// Scalars with their own `UnmarshalJSON`
// ============================================================================

/// Decodes a string-encoded value; `null` leaves `dst` alone.
fn text_value<T>(raw: &[u8], dst: &mut T, parse: fn(&str) -> Result<T, &'static str>) -> Decoded {
    if raw != b"null" {
        let mut text = String::new();
        Unmarshal::run(raw, &mut text, Unmarshal::string)?;
        *dst = parse(&text)?;
    }
    Ok(())
}

fn address(_: &mut Unmarshal, raw: &[u8], dst: &mut Address) -> Decoded {
    text_value(raw, dst, |text| {
        Address::parse(text).map_err(|err| match err {
            TypeError::InvalidAddressSize(_) => "types: invalid address byte length",
            TypeError::InvalidAddressPrefix(_) => "types: invalid address Bech32 HRP",
            _ => bech32_error(text),
        })
    })
}

fn parse_token_standard(text: &str) -> Result<ZenonTokenStandard, &'static str> {
    ZenonTokenStandard::parse(text).map_err(|err| match err {
        TypeError::InvalidZtsSize(_) => "types: invalid token standard byte length",
        TypeError::InvalidZtsPrefix(_) => "types: invalid token standard Bech32 HRP",
        _ => bech32_error(text),
    })
}

fn token_standard(_: &mut Unmarshal, raw: &[u8], dst: &mut ZenonTokenStandard) -> Decoded {
    text_value(raw, dst, parse_token_standard)
}

fn parse_hash(text: &str) -> Result<Hash, &'static str> {
    Hash::from_hex(text).map_err(|_| "types: invalid 64-character hex hash")
}

fn hash(_: &mut Unmarshal, raw: &[u8], dst: &mut Hash) -> Decoded {
    text_value(raw, dst, parse_hash)
}

/// What go-zenon-v1 `crypto.DecodeBech32Bytes` says about a string that does not decode.
fn bech32_error(text: &str) -> &'static str {
    let is_data = |b: u8| b"qpzry9x8gf2tvdw0s3jn54khce6mua7l".contains(&b.to_ascii_lowercase());
    let bytes = text.as_bytes();
    if !(8..=90).contains(&bytes.len()) {
        return "crypto: invalid bech32 string length";
    }
    if !bytes.iter().all(u8::is_ascii_graphic) {
        return "crypto: invalid bech32 character";
    }
    if bytes.iter().any(u8::is_ascii_lowercase) && bytes.iter().any(u8::is_ascii_uppercase) {
        return "crypto: mixed case in bech32 string";
    }
    match bytes.iter().rposition(|&b| b == b'1') {
        Some(end) if end >= 1 && end + 7 <= bytes.len() => {
            if bytes[end + 1..].iter().all(|&b| is_data(b)) {
                "crypto: invalid bech32 checksum"
            } else {
                "crypto: invalid bech32 character"
            }
        }
        _ => "crypto: invalid bech32 human-readable part",
    }
}

/// `jsonAmount`: decimal digits, bare or in a string. A leading `+` counts as a digit.
fn amount(raw: &[u8]) -> Result<U256, JsonError> {
    if raw == b"null" {
        return Ok(U256::ZERO);
    }
    let fail = |reason: &str| -> Result<U256, JsonError> {
        Err(JsonError::Other(format!(
            "genesis: invalid uint256 amount: {reason}"
        )))
    };
    let mut text = String::from_utf8_lossy(raw).into_owned();
    if raw.first() == Some(&b'"') {
        text = JsonCursor::new(raw).parse_string()?;
    }
    let (negative, counted) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text.as_str()),
    };
    if counted.len() > MAX_AMOUNT_DIGITS {
        return fail("jsonx: amount exceeds maximum digits");
    }
    let digits = match counted.strip_prefix('+') {
        Some(digits) if !negative => digits,
        _ => counted,
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return fail("jsonx: invalid decimal amount");
    }
    match U256::from_dec_str(digits) {
        Ok(value) if negative && !value.is_zero() => {
            fail("negative value cannot be represented as uint256")
        }
        Ok(value) => Ok(value),
        Err(_) => fail("uint256 overflow"),
    }
}

// ============================================================================
// Genesis sections
// ============================================================================

fn genesis_config(raw: &[u8]) -> Result<GenesisConfig, JsonError> {
    const FIELDS: [&str; 10] = [
        "ChainIdentifier",
        "ExtraData",
        "GenesisTimestampSec",
        "SporkAddress",
        "PillarConfig",
        "TokenConfig",
        "PlasmaConfig",
        "SwapConfig",
        "SporkConfig",
        "GenesisBlocks",
    ];
    #[derive(Default)]
    struct Plasma {
        fusions: Slice<GenesisFusionInfo>,
        variables: Option<Variables>,
    }
    let mut cfg = GenesisConfig::default();
    let mut tokens: Option<Slice<GenesisTokenInfo>> = None;
    let mut plasma: Option<Plasma> = None;
    let mut sporks: Option<Slice<Spork>> = None;
    let mut blocks: &[u8] = b"null";
    let mut d = Unmarshal::default();
    // `raw` is an object, so the type name of this anonymous struct is never printed.
    let decoded = d.fields(raw, "", "", &FIELDS, |d, field, value| match field {
        "ChainIdentifier" => d.integer(value, &mut cfg.chain_identifier, "uint64"),
        "ExtraData" => d.string(value, &mut cfg.extra_data),
        "GenesisTimestampSec" => d.integer(value, &mut cfg.genesis_timestamp_sec, "int64"),
        "SporkAddress" => d.pointer(value, &mut cfg.spork_address, address),
        "PillarConfig" => d.pointer(value, &mut cfg.pillar_config, replace(pillar_config)),
        "TokenConfig" => d.pointer(value, &mut tokens, |d, value, tokens| {
            const NAME: &str = "TokenGenesisConfig";
            const TYPE: &str = "genesis.TokenGenesisConfig";
            d.fields(value, NAME, TYPE, &["Tokens"], |d, _, value| {
                const TYPE: &str = "[]*genesis.TokenGenesisInfo";
                d.slice(value, tokens, TYPE, replace(token_info))
            })
        }),
        "PlasmaConfig" => d.pointer(value, &mut plasma, |d, value, plasma| {
            const NAME: &str = "PlasmaGenesisConfig";
            const TYPE: &str = "genesis.PlasmaGenesisConfig";
            let fields = ["Fusions", "Variables"];
            d.fields(value, NAME, TYPE, &fields, |d, field, value| match field {
                "Fusions" => {
                    const TYPE: &str = "[]*genesis.FusionGenesisInfo";
                    d.slice(value, &mut plasma.fusions, TYPE, replace(fusion_info))
                }
                _ => d.pointer(value, &mut plasma.variables, plasma_variables),
            })
        }),
        "SwapConfig" => d.pointer(value, &mut cfg.swap_config, replace(swap_config)),
        "SporkConfig" => d.pointer(value, &mut sporks, |d, value, sporks| {
            const NAME: &str = "SporkGenesisConfig";
            const TYPE: &str = "genesis.SporkGenesisConfig";
            d.fields(value, NAME, TYPE, &["Sporks"], |d, _, value| {
                d.slice(value, sporks, "[]*genesis.SporkGenesisInfo", spork_info)
            })
        }),
        _ => {
            blocks = value;
            Ok(())
        }
    });
    decoded.map_err(|err| d.add_context(err))?;
    if let Some(err) = d.saved {
        return Err(err);
    }

    cfg.token_config = tokens.map(|tokens| TokenContractConfig {
        tokens: into_vec(tokens),
    });
    cfg.plasma_config = plasma.map(|plasma| PlasmaContractConfig {
        fusions: into_vec(plasma.fusions),
        variables: plasma.variables.map(|v| v.0),
    });
    cfg.spork_config = sporks.map(|sporks| SporkConfig {
        sporks: into_vec(sporks),
    });
    genesis_blocks(blocks, &mut cfg)?;
    Ok(cfg)
}

/// `GenesisBlocks`: the list itself, or `{"Blocks": [...], "SporkAddress": "..."}`, whose spork
/// address counts when the document has none at the top level.
fn genesis_blocks(raw: &[u8], cfg: &mut GenesisConfig) -> Decoded {
    const TYPE: &str = "[]*genesis.GenesisBlockConfig";
    let mut blocks: Slice<GenesisBlockConfig> = None;
    match raw.first() {
        Some(b'n') => {}
        Some(b'[') => Unmarshal::run(raw, &mut blocks, |d, raw, blocks| {
            d.slice(raw, blocks, TYPE, replace(block_config))
        })?,
        Some(b'{') => {
            let mut spork_address = None;
            Unmarshal::run(raw, &mut blocks, |d, raw, blocks| {
                let fields = ["Blocks", "SporkAddress"];
                // `raw` is an object here too.
                d.fields(raw, "", "", &fields, |d, field, value| match field {
                    "Blocks" => d.slice(value, blocks, TYPE, replace(block_config)),
                    _ => d.pointer(value, &mut spork_address, address),
                })
            })?;
            cfg.spork_address = cfg.spork_address.or(spork_address);
        }
        _ => return Err(JsonError::invalid("GenesisBlocks must be array or object")),
    }
    cfg.genesis_blocks = blocks.map(|blocks| GenesisBlocksConfig {
        blocks: blocks.into_vec(),
    });
    Ok(())
}

fn block_config(raw: &[u8]) -> Result<GenesisBlockConfig, JsonError> {
    const TYPE: &str = r#"struct { Address types.Address "json:\"Address\""; BalanceList json.RawMessage "json:\"BalanceList\"" }"#;
    let mut block = GenesisBlockConfig::default();
    let mut balances: &[u8] = b"null";
    Unmarshal::run(raw, &mut block.address, |d, raw, dst| {
        let fields = ["Address", "BalanceList"];
        d.fields(raw, "", TYPE, &fields, |d, field, value| match field {
            "Address" => address(d, value, dst),
            _ => {
                balances = value;
                Ok(())
            }
        })
    })?;
    match balances.first() {
        Some(b'n') => {}
        Some(b'{') => for_each_member(balances, |key, value| {
            let zts = parse_token_standard(key).map_err(|err| {
                let key = go_quote(key);
                JsonError::invalid(format_args!(
                    "invalid balanceList token standard {key}: {err}"
                ))
            })?;
            block.balance_list.insert(zts, amount(value)?);
            Ok(())
        })?,
        _ => return Err(JsonError::invalid("BalanceList must be a JSON object")),
    }
    Ok(block)
}

fn pillar_config(raw: &[u8]) -> Result<PillarContractConfig, JsonError> {
    let mut pillars: Slice<GenesisPillarInfo> = None;
    let mut delegations: Slice<DelegationInfo> = None;
    let mut legacy_entries: Slice<LegacyPillarEntry> = None;
    iter_object(raw, |key, value| match key.to_ascii_lowercase().as_str() {
        "pillars" => Unmarshal::run(value, &mut pillars, |d, raw, dst| {
            const TYPE: &str = "[]*genesis.PillarGenesisInfo";
            d.slice(raw, dst, TYPE, replace(pillar_info))
        }),
        "delegations" => Unmarshal::run(value, &mut delegations, |d, raw, dst| {
            const TYPE: &str = "[]*genesis.DelegationGenesisInfo";
            d.slice(raw, dst, TYPE, delegation_info)
        }),
        "legacyentries" | "legacypillars" => {
            Unmarshal::run(value, &mut legacy_entries, |d, raw, dst| {
                const TYPE: &str = "[]*genesis.LegacyPillarGenesisInfo";
                d.slice(raw, dst, TYPE, replace(legacy_pillar))
            })
        }
        _ => Ok(()),
    })?;
    Ok(PillarContractConfig {
        pillars: into_vec(pillars),
        delegations: into_vec(delegations),
        legacy_entries: into_vec(legacy_entries),
    })
}

fn pillar_info(raw: &[u8]) -> Result<GenesisPillarInfo, JsonError> {
    const TYPE: &str = r#"struct { Name string "json:\"Name\""; BlockProducingAddress types.Address "json:\"BlockProducingAddress\""; RewardWithdrawAddress types.Address "json:\"RewardWithdrawAddress\""; StakeAddress types.Address "json:\"StakeAddress\""; Amount genesis.jsonAmount "json:\"Amount\""; RegistrationTime int64 "json:\"RegistrationTime\""; RevokeTime int64 "json:\"RevokeTime\""; GiveBlockRewardPercentage uint8 "json:\"GiveBlockRewardPercentage\""; GiveDelegateRewardPercentage uint8 "json:\"GiveDelegateRewardPercentage\""; PillarType uint8 "json:\"PillarType\"" }"#;
    const FIELDS: [&str; 10] = [
        "Name",
        "BlockProducingAddress",
        "RewardWithdrawAddress",
        "StakeAddress",
        "Amount",
        "RegistrationTime",
        "RevokeTime",
        "GiveBlockRewardPercentage",
        "GiveDelegateRewardPercentage",
        "PillarType",
    ];
    let mut pillar = GenesisPillarInfo::default();
    Unmarshal::run(raw, &mut pillar, |d, raw, p| {
        d.fields(raw, "", TYPE, &FIELDS, |d, field, value| match field {
            "Name" => d.string(value, &mut p.name),
            "BlockProducingAddress" => address(d, value, &mut p.block_producing_address),
            "RewardWithdrawAddress" => address(d, value, &mut p.reward_withdraw_address),
            "StakeAddress" => address(d, value, &mut p.stake_address),
            "Amount" => replace(amount)(d, value, &mut p.amount),
            "RegistrationTime" => d.integer(value, &mut p.registration_time, "int64"),
            "RevokeTime" => d.integer(value, &mut p.revoke_time, "int64"),
            "GiveBlockRewardPercentage" => {
                d.integer(value, &mut p.give_block_reward_percentage, "uint8")
            }
            "GiveDelegateRewardPercentage" => {
                d.integer(value, &mut p.give_delegate_reward_percentage, "uint8")
            }
            _ => d.integer(value, &mut p.pillar_type, "uint8"),
        })
    })?;
    Ok(pillar)
}

fn delegation_info(d: &mut Unmarshal, raw: &[u8], dst: &mut DelegationInfo) -> Decoded {
    const NAME: &str = "DelegationGenesisInfo";
    const TYPE: &str = "genesis.DelegationGenesisInfo";
    let fields = ["Name", "Backer"];
    d.fields(raw, NAME, TYPE, &fields, |d, field, value| match field {
        "Name" => d.string(value, &mut dst.name),
        _ => address(d, value, &mut dst.backer),
    })
}

fn legacy_pillar(raw: &[u8]) -> Result<LegacyPillarEntry, JsonError> {
    let mut entry = LegacyPillarEntry::default();
    iter_object(raw, |key, value| match key.to_ascii_lowercase().as_str() {
        "keyidhash" => Unmarshal::run(value, &mut entry.key_id_hash, hash),
        "pillarcount" | "numpillars" => {
            Unmarshal::run(value, &mut entry.pillar_count, |d, raw, dst| {
                d.integer(raw, dst, "uint8")
            })
        }
        _ => Ok(()),
    })?;
    Ok(entry)
}

fn token_info(raw: &[u8]) -> Result<GenesisTokenInfo, JsonError> {
    const TYPE: &str = r#"struct { Owner types.Address "json:\"Owner\""; TokenName string "json:\"TokenName\""; TokenSymbol string "json:\"TokenSymbol\""; TokenDomain string "json:\"TokenDomain\""; TotalSupply genesis.jsonAmount "json:\"TotalSupply\""; MaxSupply genesis.jsonAmount "json:\"MaxSupply\""; Decimals uint8 "json:\"Decimals\""; IsMintable bool "json:\"IsMintable\""; IsBurnable bool "json:\"IsBurnable\""; IsUtility bool "json:\"IsUtility\""; TokenStandard types.ZenonTokenStandard "json:\"TokenStandard\"" }"#;
    const FIELDS: [&str; 11] = [
        "Owner",
        "TokenName",
        "TokenSymbol",
        "TokenDomain",
        "TotalSupply",
        "MaxSupply",
        "Decimals",
        "IsMintable",
        "IsBurnable",
        "IsUtility",
        "TokenStandard",
    ];
    let mut token = GenesisTokenInfo::default();
    Unmarshal::run(raw, &mut token, |d, raw, t| {
        d.fields(raw, "", TYPE, &FIELDS, |d, field, value| match field {
            "Owner" => address(d, value, &mut t.owner),
            "TokenName" => d.string(value, &mut t.token_name),
            "TokenSymbol" => d.string(value, &mut t.token_symbol),
            "TokenDomain" => d.string(value, &mut t.token_domain),
            "TotalSupply" => replace(amount)(d, value, &mut t.total_supply),
            "MaxSupply" => replace(amount)(d, value, &mut t.max_supply),
            "Decimals" => d.integer(value, &mut t.decimals, "uint8"),
            "IsMintable" => d.boolean(value, &mut t.is_mintable),
            "IsBurnable" => d.boolean(value, &mut t.is_burnable),
            "IsUtility" => d.boolean(value, &mut t.is_utility),
            _ => token_standard(d, value, &mut t.token_standard),
        })
    })?;
    Ok(token)
}

fn fusion_info(raw: &[u8]) -> Result<GenesisFusionInfo, JsonError> {
    let mut fusion = GenesisFusionInfo::default();
    iter_object(raw, |key, value| match key.to_ascii_lowercase().as_str() {
        "owner" => Unmarshal::run(value, &mut fusion.owner, address),
        "id" => Unmarshal::run(value, &mut fusion.id, hash),
        "amount" => {
            fusion.amount = amount(value)?;
            Ok(())
        }
        "withdrawheight" | "expirationheight" => {
            Unmarshal::run(value, &mut fusion.expiration_height, |d, raw, dst| {
                d.integer(raw, dst, "uint64")
            })
        }
        "beneficiaryaddress" | "beneficiary" => {
            Unmarshal::run(value, &mut fusion.beneficiary, address)
        }
        _ => Ok(()),
    })?;
    Ok(fusion)
}

/// [`PlasmaVariables`] starting from Go's zero values instead of the protocol defaults: a key the
/// document leaves out must fail the bounds check.
struct Variables(PlasmaVariables);

impl Default for Variables {
    fn default() -> Self {
        Self(PlasmaVariables {
            max_base_plasma_in_momentum: 0,
            fused_plasma_target: 0,
            pow_plasma_target: 0,
            max_price_change_percent: 0,
            price_change_denominator: 0,
        })
    }
}

fn plasma_variables(d: &mut Unmarshal, raw: &[u8], dst: &mut Variables) -> Decoded {
    const NAME: &str = "PlasmaVariablesGenesisInfo";
    const TYPE: &str = "genesis.PlasmaVariablesGenesisInfo";
    const FIELDS: [&str; 5] = [
        "MaxBasePlasmaInMomentum",
        "FusedPlasmaTarget",
        "PowPlasmaTarget",
        "MaxPriceChangePercent",
        "PriceChangeDenominator",
    ];
    let v = &mut dst.0;
    d.fields(raw, NAME, TYPE, &FIELDS, |d, field, value| match field {
        "MaxBasePlasmaInMomentum" => d.integer(value, &mut v.max_base_plasma_in_momentum, "uint64"),
        "FusedPlasmaTarget" => d.integer(value, &mut v.fused_plasma_target, "uint64"),
        "PowPlasmaTarget" => d.integer(value, &mut v.pow_plasma_target, "uint64"),
        "MaxPriceChangePercent" => d.integer(value, &mut v.max_price_change_percent, "uint8"),
        _ => d.integer(value, &mut v.price_change_denominator, "uint8"),
    })
}

/// `SwapConfig`, whose entries are a list or an object keyed by hash. The object form keeps the
/// last entry of a repeated hash and is ordered by hash.
fn swap_config(raw: &[u8]) -> Result<SwapContractConfig, JsonError> {
    const TYPE: &str = r#"struct { Entries json.RawMessage "json:\"Entries\"" }"#;
    let mut entries: &[u8] = b"null";
    Unmarshal::run(raw, &mut entries, |d, raw, entries| {
        d.fields(raw, "", TYPE, &["Entries"], |_, _, value| {
            *entries = value;
            Ok(())
        })
    })?;
    let entries = match entries.first() {
        Some(b'n') => Vec::new(),
        Some(b'[') => {
            let mut list: Slice<GenesisSwapAssets> = None;
            Unmarshal::run(entries, &mut list, |d, raw, dst| {
                d.slice(raw, dst, "[]*genesis.SwapGenesisEntry", replace(swap_entry))
            })?;
            into_vec(list)
        }
        Some(b'{') => {
            const TYPE: &str = r#"struct { Znn genesis.jsonAmount "json:\"Znn\""; Qsr genesis.jsonAmount "json:\"Qsr\"" }"#;
            let mut by_hash = BTreeMap::new();
            for_each_member(entries, |key, value| {
                let key_id_hash = parse_hash(key).map_err(|err| {
                    let key = go_quote(key);
                    JsonError::invalid(format_args!("invalid swap keyIdHash {key}: {err}"))
                })?;
                let mut entry = swap_assets(value, TYPE, &["Znn", "Qsr"])?;
                entry.key_id_hash = key_id_hash;
                by_hash.insert(key_id_hash, Some(entry));
                Ok(())
            })?;
            by_hash.into_values().collect()
        }
        _ => {
            return Err(JsonError::invalid(
                "SwapConfig.Entries must be array or object",
            ))
        }
    };
    Ok(SwapContractConfig { entries })
}

fn swap_entry(raw: &[u8]) -> Result<GenesisSwapAssets, JsonError> {
    const TYPE: &str = r#"struct { KeyIdHash types.Hash "json:\"KeyIdHash\""; Znn genesis.jsonAmount "json:\"Znn\""; Qsr genesis.jsonAmount "json:\"Qsr\"" }"#;
    swap_assets(raw, TYPE, &["Znn", "Qsr", "KeyIdHash"])
}

fn swap_assets(
    raw: &[u8],
    target: &'static str,
    fields: &[&'static str],
) -> Result<GenesisSwapAssets, JsonError> {
    let mut entry = GenesisSwapAssets::default();
    Unmarshal::run(raw, &mut entry, |d, raw, e| {
        d.fields(raw, "", target, fields, |d, field, value| match field {
            "Znn" => replace(amount)(d, value, &mut e.znn),
            "Qsr" => replace(amount)(d, value, &mut e.qsr),
            _ => hash(d, value, &mut e.key_id_hash),
        })
    })?;
    Ok(entry)
}

fn spork_info(d: &mut Unmarshal, raw: &[u8], dst: &mut Spork) -> Decoded {
    const NAME: &str = "SporkGenesisInfo";
    const TYPE: &str = "genesis.SporkGenesisInfo";
    const FIELDS: [&str; 5] = [
        "Id",
        "Name",
        "Description",
        "Activated",
        "EnforcementHeight",
    ];
    d.fields(raw, NAME, TYPE, &FIELDS, |d, field, value| match field {
        "Id" => hash(d, value, &mut dst.id),
        "Name" => d.string(value, &mut dst.name),
        "Description" => d.string(value, &mut dst.description),
        "Activated" => d.boolean(value, &mut dst.activated),
        _ => d.integer(value, &mut dst.enforcement_height, "uint64"),
    })
}
