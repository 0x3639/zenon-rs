//! Go `encoding/json` (`json.NewDecoder.Decode`) compatible decoder for [`GenesisConfig`].
//!
//! Replicates Go 1.27 `encoding/json` v1 API (`!goexperiment.jsonv2`: `scanner.go`,
//! `stream.go::readValue`, `decode.go`, matching Go's `MergeWithLegacySemantics` behavior)
//! byte-for-byte for `chain/genesis/config.go::ReadGenesisConfigFromFile`:
//!
//! 1. **Phase 1 (`scan_one_json_value`)** — Exact 1:1 port of Go's `scanner` + `Decoder.readValue`:
//!    - Enforces `maxNestingDepth = 10_000` across the entire value (including skipped unknown fields).
//!    - Stops cleanly at the end of the first top-level JSON value (ignoring trailing bytes after
//!      the value, matching `json.NewDecoder(file).Decode`).
//!    - Maps `EOF` and `unexpected EOF` (empty input or truncated JSON, including truncated numbers
//!      such as `-`, `1.`, `1e`, `1e+` and truncated containers up to depth 10,000) to
//!      [`GenesisError::IncompleteGenesisJson`] before any type-level unmarshaling runs.
//!    - Maps syntax errors and depth `> 10_000` (even if truncated) to
//!      [`GenesisError::InvalidGenesisJson`].
//! 2. **Phase 2 (`JsonDecoder`)** — Exact Go `decode.go` semantics on the scanned top-level value:
//!    - Case-insensitive struct key matching via Go Unicode simple case folding
//!      (`bytes.EqualFold` / `unicode.SimpleFold`: ASCII fold plus `U+212A` `K` -> `k` and
//!      `U+017F` `ſ` -> `s`).
//!    - Duplicate keys allowed everywhere: last wins for scalars/pointers; pointer-to-struct,
//!      slices (`[]*T`, including Go's backing-array slot retention across shrink-then-regrow
//!      occurrences via `GoSliceBuf`), and maps (`BalanceList`) merge in place (with `null` being
//!      a no-op on value fields and clearing pointers, slices, and maps, and `[]` resetting slices).
//!    - `-0` accepted for signed `int64` and `*big.Int` fields (`0`), rejected for unsigned
//!      `uint64` and `uint8` fields (`strconv.ParseInt` / `big.Int.UnmarshalJSON` vs
//!      `strconv.ParseUint`).
//!    - Invalid raw UTF-8 bytes and lone UTF-16 surrogates in JSON strings replaced with `U+FFFD`
//!      (matching Go `unquoteBytes` + `utf8.DecodeRune`), while raw `< 0x20` control bytes are
//!      rejected.
//!    - Strict JSON container kinds: structs and maps require `{...}` (or `null`), rejecting `[...]`;
//!      slices require `[...]` (or `null`), rejecting `{...}`.
//!    - Iterative heap-stack unknown-field skipping (O(1) Rust call-stack space at depth 10,000).

use std::collections::BTreeMap;

use num_bigint::BigInt;
use zenon_abi::abi::GoString;
use zenon_abi::definition::{DelegationInfo, LegacyPillarEntry, Spork};
use zenon_common::types::{Address, Hash, ZenonTokenStandard};

use crate::config::{
    GenesisBlockConfig, GenesisBlocksConfig, GenesisConfig, GenesisFusionInfo, GenesisPillarInfo,
    GenesisSwapAssets, GenesisTokenInfo, PillarContractConfig, PlasmaContractConfig, SporkConfig,
    SwapContractConfig, TokenContractConfig,
};
use crate::errors::GenesisError;

/// Maximum open JSON delimiter (`{` / `[`) nesting depth, matching Go `encoding/json`'s
/// `maxNestingDepth = 10000`.
pub(crate) const JSON_MAX_NESTING_DEPTH: usize = 10_000;

/// Decodes a [`GenesisConfig`] from raw JSON bytes with 1:1 Go `json.NewDecoder.Decode` parity.
pub(crate) fn decode_genesis_config_json(bytes: &[u8]) -> Result<GenesisConfig, GenesisError> {
    let value_slice = scan_one_json_value(bytes)?;
    let mut dec = JsonDecoder::new(value_slice);
    let mut buf = GenesisConfigBuf::default();
    dec.decode_root_genesis_config(&mut buf)?;
    Ok(buf.into_config())
}

// ============================================================================
// Go slice backing-array decode buffers
// ============================================================================

/// Models a Go `[]*T` slice during `encoding/json` decoding so shrinking a non-empty slice
/// (`v.SetLen(i)`) retains previously decoded backing-array elements past `len` for reuse if a
/// later repeated key regrows the slice (`v.SetLen(i + 1)`), while `null` (`v.SetZero()`) and
/// `[]` (`reflect.MakeSlice(..., 0, 0)`) clear the backing array.
struct GoSliceBuf<T> {
    slots: Vec<Option<T>>,
    len: usize,
}

impl<T> Default for GoSliceBuf<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            len: 0,
        }
    }
}

impl<T> GoSliceBuf<T> {
    fn clear(&mut self) {
        self.slots.clear();
        self.len = 0;
    }

    fn into_vec(mut self) -> Vec<Option<T>> {
        self.slots.truncate(self.len);
        self.slots
    }
}

#[derive(Default)]
struct GenesisConfigBuf {
    chain_identifier: u64,
    extra_data: String,
    genesis_timestamp_sec: i64,
    spork_address: Option<Address>,
    pillar_config: Option<PillarContractConfigBuf>,
    token_config: Option<TokenContractConfigBuf>,
    plasma_config: Option<PlasmaContractConfigBuf>,
    swap_config: Option<SwapContractConfigBuf>,
    spork_config: Option<SporkConfigBuf>,
    genesis_blocks: Option<GenesisBlocksConfigBuf>,
}

impl GenesisConfigBuf {
    fn into_config(self) -> GenesisConfig {
        GenesisConfig {
            chain_identifier: self.chain_identifier,
            extra_data: self.extra_data,
            genesis_timestamp_sec: self.genesis_timestamp_sec,
            spork_address: self.spork_address,
            pillar_config: self.pillar_config.map(|c| PillarContractConfig {
                pillars: c.pillars.into_vec(),
                delegations: c.delegations.into_vec(),
                legacy_entries: c.legacy_entries.into_vec(),
            }),
            token_config: self.token_config.map(|c| TokenContractConfig {
                tokens: c.tokens.into_vec(),
            }),
            plasma_config: self.plasma_config.map(|c| PlasmaContractConfig {
                fusions: c.fusions.into_vec(),
            }),
            swap_config: self.swap_config.map(|c| SwapContractConfig {
                entries: c.entries.into_vec(),
            }),
            spork_config: self.spork_config.map(|c| SporkConfig {
                sporks: c.sporks.into_vec(),
            }),
            genesis_blocks: self.genesis_blocks.map(|c| GenesisBlocksConfig {
                blocks: c.blocks.into_vec(),
            }),
        }
    }
}

#[derive(Default)]
struct PillarContractConfigBuf {
    pillars: GoSliceBuf<GenesisPillarInfo>,
    delegations: GoSliceBuf<DelegationInfo>,
    legacy_entries: GoSliceBuf<LegacyPillarEntry>,
}

#[derive(Default)]
struct TokenContractConfigBuf {
    tokens: GoSliceBuf<GenesisTokenInfo>,
}

#[derive(Default)]
struct PlasmaContractConfigBuf {
    fusions: GoSliceBuf<GenesisFusionInfo>,
}

#[derive(Default)]
struct SwapContractConfigBuf {
    entries: GoSliceBuf<GenesisSwapAssets>,
}

#[derive(Default)]
struct SporkConfigBuf {
    sporks: GoSliceBuf<Spork>,
}

#[derive(Default)]
struct GenesisBlocksConfigBuf {
    blocks: GoSliceBuf<GenesisBlockConfig>,
}

// ============================================================================
// Phase 1: Exact 1:1 port of Go encoding/json/scanner.go + stream.go::readValue
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanOp {
    Continue,
    BeginLiteral,
    BeginObject,
    ObjectKey,
    ObjectValue,
    EndObject,
    BeginArray,
    ArrayValue,
    EndArray,
    SkipSpace,
    End,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    ObjectKey,
    ObjectValue,
    ArrayValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepState {
    BeginValue,
    BeginValueOrEmpty,
    BeginStringOrEmpty,
    BeginString,
    EndValue,
    EndTop,
    InString,
    InStringEsc,
    InStringEscU,
    InStringEscU1,
    InStringEscU12,
    InStringEscU123,
    Neg,
    Zero,
    One,
    Dot,
    Dot0,
    E,
    ESign,
    E0,
    T,
    Tr,
    Tru,
    F,
    Fa,
    Fal,
    Fals,
    N,
    Nu,
    Nul,
    Error,
}

#[inline]
const fn is_space(c: u8) -> bool {
    c <= b' ' && (c == b' ' || c == b'\t' || c == b'\r' || c == b'\n')
}

struct GoScanner {
    state: StepState,
    end_top: bool,
    parse_state: Vec<ParseState>,
}

impl GoScanner {
    fn new() -> Self {
        Self {
            state: StepState::BeginValue,
            end_top: false,
            parse_state: Vec::new(),
        }
    }

    #[inline]
    fn error(&mut self) -> ScanOp {
        self.state = StepState::Error;
        ScanOp::Error
    }

    #[inline]
    fn push_parse_state(&mut self, ps: ParseState, success: ScanOp) -> ScanOp {
        self.parse_state.push(ps);
        if self.parse_state.len() <= JSON_MAX_NESTING_DEPTH {
            success
        } else {
            self.error()
        }
    }

    #[inline]
    fn pop_parse_state(&mut self) {
        self.parse_state.pop();
        if self.parse_state.is_empty() {
            self.state = StepState::EndTop;
            self.end_top = true;
        } else {
            self.state = StepState::EndValue;
        }
    }

    #[inline]
    fn state_begin_value(&mut self, c: u8) -> ScanOp {
        if is_space(c) {
            return ScanOp::SkipSpace;
        }
        match c {
            b'{' => {
                self.state = StepState::BeginStringOrEmpty;
                self.push_parse_state(ParseState::ObjectKey, ScanOp::BeginObject)
            }
            b'[' => {
                self.state = StepState::BeginValueOrEmpty;
                self.push_parse_state(ParseState::ArrayValue, ScanOp::BeginArray)
            }
            b'"' => {
                self.state = StepState::InString;
                ScanOp::BeginLiteral
            }
            b'-' => {
                self.state = StepState::Neg;
                ScanOp::BeginLiteral
            }
            b'0' => {
                self.state = StepState::Zero;
                ScanOp::BeginLiteral
            }
            b't' => {
                self.state = StepState::T;
                ScanOp::BeginLiteral
            }
            b'f' => {
                self.state = StepState::F;
                ScanOp::BeginLiteral
            }
            b'n' => {
                self.state = StepState::N;
                ScanOp::BeginLiteral
            }
            b'1'..=b'9' => {
                self.state = StepState::One;
                ScanOp::BeginLiteral
            }
            _ => self.error(),
        }
    }

    #[inline]
    fn state_begin_string(&mut self, c: u8) -> ScanOp {
        if is_space(c) {
            return ScanOp::SkipSpace;
        }
        if c == b'"' {
            self.state = StepState::InString;
            return ScanOp::BeginLiteral;
        }
        self.error()
    }

    #[inline]
    fn state_end_top(&mut self, c: u8) -> ScanOp {
        if !is_space(c) {
            self.state = StepState::Error;
        }
        ScanOp::End
    }

    #[inline]
    fn state_end_value(&mut self, c: u8) -> ScanOp {
        if self.parse_state.is_empty() {
            self.state = StepState::EndTop;
            self.end_top = true;
            return self.state_end_top(c);
        }
        if is_space(c) {
            self.state = StepState::EndValue;
            return ScanOp::SkipSpace;
        }
        let last_idx = self.parse_state.len() - 1;
        match self.parse_state[last_idx] {
            ParseState::ObjectKey => {
                if c == b':' {
                    self.parse_state[last_idx] = ParseState::ObjectValue;
                    self.state = StepState::BeginValue;
                    ScanOp::ObjectKey
                } else {
                    self.error()
                }
            }
            ParseState::ObjectValue => {
                if c == b',' {
                    self.parse_state[last_idx] = ParseState::ObjectKey;
                    self.state = StepState::BeginString;
                    ScanOp::ObjectValue
                } else if c == b'}' {
                    self.pop_parse_state();
                    ScanOp::EndObject
                } else {
                    self.error()
                }
            }
            ParseState::ArrayValue => {
                if c == b',' {
                    self.state = StepState::BeginValue;
                    ScanOp::ArrayValue
                } else if c == b']' {
                    self.pop_parse_state();
                    ScanOp::EndArray
                } else {
                    self.error()
                }
            }
        }
    }

    #[inline]
    fn state_zero(&mut self, c: u8) -> ScanOp {
        if c == b'.' {
            self.state = StepState::Dot;
            return ScanOp::Continue;
        }
        if c == b'e' || c == b'E' {
            self.state = StepState::E;
            return ScanOp::Continue;
        }
        self.state_end_value(c)
    }

    #[inline]
    fn state_e_sign(&mut self, c: u8) -> ScanOp {
        if c.is_ascii_digit() {
            self.state = StepState::E0;
            ScanOp::Continue
        } else {
            self.error()
        }
    }

    #[inline]
    fn step(&mut self, c: u8) -> ScanOp {
        match self.state {
            StepState::BeginValue => self.state_begin_value(c),
            StepState::BeginValueOrEmpty => {
                if is_space(c) {
                    ScanOp::SkipSpace
                } else if c == b']' {
                    self.state_end_value(c)
                } else {
                    self.state_begin_value(c)
                }
            }
            StepState::BeginStringOrEmpty => {
                if is_space(c) {
                    ScanOp::SkipSpace
                } else if c == b'}' {
                    if let Some(last) = self.parse_state.last_mut() {
                        *last = ParseState::ObjectValue;
                    }
                    self.state_end_value(c)
                } else {
                    self.state_begin_string(c)
                }
            }
            StepState::BeginString => self.state_begin_string(c),
            StepState::EndValue => self.state_end_value(c),
            StepState::EndTop => self.state_end_top(c),
            StepState::InString => {
                if c == b'"' {
                    self.state = StepState::EndValue;
                    ScanOp::Continue
                } else if c == b'\\' {
                    self.state = StepState::InStringEsc;
                    ScanOp::Continue
                } else if c < 0x20 {
                    self.error()
                } else {
                    ScanOp::Continue
                }
            }
            StepState::InStringEsc => match c {
                b'b' | b'f' | b'n' | b'r' | b't' | b'\\' | b'/' | b'"' => {
                    self.state = StepState::InString;
                    ScanOp::Continue
                }
                b'u' => {
                    self.state = StepState::InStringEscU;
                    ScanOp::Continue
                }
                _ => self.error(),
            },
            StepState::InStringEscU => {
                if c.is_ascii_hexdigit() {
                    self.state = StepState::InStringEscU1;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::InStringEscU1 => {
                if c.is_ascii_hexdigit() {
                    self.state = StepState::InStringEscU12;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::InStringEscU12 => {
                if c.is_ascii_hexdigit() {
                    self.state = StepState::InStringEscU123;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::InStringEscU123 => {
                if c.is_ascii_hexdigit() {
                    self.state = StepState::InString;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Neg => {
                if c == b'0' {
                    self.state = StepState::Zero;
                    ScanOp::Continue
                } else if matches!(c, b'1'..=b'9') {
                    self.state = StepState::One;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::One => {
                if c.is_ascii_digit() {
                    ScanOp::Continue
                } else {
                    self.state_zero(c)
                }
            }
            StepState::Zero => self.state_zero(c),
            StepState::Dot => {
                if c.is_ascii_digit() {
                    self.state = StepState::Dot0;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Dot0 => {
                if c.is_ascii_digit() {
                    ScanOp::Continue
                } else if c == b'e' || c == b'E' {
                    self.state = StepState::E;
                    ScanOp::Continue
                } else {
                    self.state_end_value(c)
                }
            }
            StepState::E => {
                if c == b'+' || c == b'-' {
                    self.state = StepState::ESign;
                    ScanOp::Continue
                } else {
                    self.state_e_sign(c)
                }
            }
            StepState::ESign => self.state_e_sign(c),
            StepState::E0 => {
                if c.is_ascii_digit() {
                    ScanOp::Continue
                } else {
                    self.state_end_value(c)
                }
            }
            StepState::T => {
                if c == b'r' {
                    self.state = StepState::Tr;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Tr => {
                if c == b'u' {
                    self.state = StepState::Tru;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Tru => {
                if c == b'e' {
                    self.state = StepState::EndValue;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::F => {
                if c == b'a' {
                    self.state = StepState::Fa;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Fa => {
                if c == b'l' {
                    self.state = StepState::Fal;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Fal => {
                if c == b's' {
                    self.state = StepState::Fals;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Fals => {
                if c == b'e' {
                    self.state = StepState::EndValue;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::N => {
                if c == b'u' {
                    self.state = StepState::Nu;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Nu => {
                if c == b'l' {
                    self.state = StepState::Nul;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Nul => {
                if c == b'l' {
                    self.state = StepState::EndValue;
                    ScanOp::Continue
                } else {
                    self.error()
                }
            }
            StepState::Error => ScanOp::Error,
        }
    }
}

/// Scans exactly one top-level JSON value from `bytes`, mirroring Go `json.Decoder.readValue`.
fn scan_one_json_value(bytes: &[u8]) -> Result<&[u8], GenesisError> {
    let mut scan = GoScanner::new();
    for (i, &c) in bytes.iter().enumerate() {
        match scan.step(c) {
            ScanOp::End => {
                // `scanEnd` is delayed by one byte: the value ended before `bytes[i]`.
                return Ok(&bytes[..i]);
            }
            ScanOp::EndObject | ScanOp::EndArray => {
                // Avoid needing a lookahead byte after a top-level `}` or `]` by probing with `' '`.
                if scan.state_end_value(b' ') == ScanOp::End {
                    return Ok(&bytes[..=i]);
                }
            }
            ScanOp::Error => {
                return Err(GenesisError::InvalidGenesisJson);
            }
            _ => {}
        }
    }
    // Reached EOF: mirrors `stream.go` lines 141-150.
    // If feeding a synthetic `' '` finishes the value, return it; otherwise both `io.EOF`
    // (empty/whitespace) and `io.ErrUnexpectedEOF` (truncated value) map to `IncompleteGenesisJson`.
    if scan.step(b' ') == ScanOp::End {
        return Ok(bytes);
    }
    Err(GenesisError::IncompleteGenesisJson)
}

// ============================================================================
// Phase 2: Go encoding/json key folding, UTF-8/surrogate unquoting, and decoding
// ============================================================================

/// Compares a decoded JSON object key against an ASCII struct field name using Go
/// `encoding/json`'s exact Unicode simple case folding (`bytes.EqualFold` / `unicode.SimpleFold`).
///
/// Across all Unicode scalar values, the only non-ASCII code points that fold to ASCII letters
/// are `U+212A` (Kelvin sign `K` -> `k`/`K`) and `U+017F` (Latin small letter long s `ſ` -> `s`/`S`).
#[inline]
fn go_json_key_eq(key: &str, ascii_field: &str) -> bool {
    if key.is_ascii() {
        return key.eq_ignore_ascii_case(ascii_field);
    }
    let mut key_chars = key.chars();
    for want in ascii_field.bytes() {
        let Some(ch) = key_chars.next() else {
            return false;
        };
        let folded = match ch {
            '\u{212A}' => b'k',
            '\u{017F}' => b's',
            c if c.is_ascii() => (c as u8).to_ascii_lowercase(),
            _ => return false,
        };
        if folded != want.to_ascii_lowercase() {
            return false;
        }
    }
    key_chars.next().is_none()
}

/// Appends raw bytes to `out`, substituting `U+FFFD` for every invalid UTF-8 byte identically
/// to Go `encoding/json`'s `unquoteBytes` (`utf8.DecodeRune` loop).
fn push_go_utf8_lossy(out: &mut String, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(valid) => {
                out.push_str(valid);
                return;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    if let Ok(valid) = std::str::from_utf8(&bytes[..valid_up_to]) {
                        out.push_str(valid);
                    }
                }
                out.push(char::REPLACEMENT_CHARACTER);
                bytes = &bytes[valid_up_to + 1..];
            }
        }
    }
}

struct JsonDecoder<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonDecoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline]
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if is_space(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn is_null(&self) -> bool {
        self.peek() == Some(b'n')
    }

    #[inline]
    fn expect_byte(&mut self, expected: u8) -> Result<(), GenesisError> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(GenesisError::InvalidGenesisJson)
        }
    }

    #[inline]
    fn consume_literal(&mut self, lit: &[u8]) -> Result<(), GenesisError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(GenesisError::InvalidGenesisJson)
        }
    }

    #[inline]
    fn consume_null(&mut self) -> Result<(), GenesisError> {
        self.consume_literal(b"null")
    }

    fn parse_hex4(&mut self) -> Result<u16, GenesisError> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or(GenesisError::InvalidGenesisJson)?;
        let mut val = 0u16;
        for &b in slice {
            let digit = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => return Err(GenesisError::InvalidGenesisJson),
            };
            val = (val << 4) | digit;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, GenesisError> {
        self.skip_ws();
        self.expect_byte(b'"')?;
        let start = self.pos;

        // Fast path: scan until closing quote or first escape.
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'"' {
                let slice = &self.bytes[start..self.pos];
                self.pos += 1;
                return Ok(match std::str::from_utf8(slice) {
                    Ok(valid) => valid.to_owned(),
                    Err(_) => {
                        let mut out = String::with_capacity(slice.len());
                        push_go_utf8_lossy(&mut out, slice);
                        out
                    }
                });
            }
            if b == b'\\' {
                break;
            }
            if b < 0x20 {
                return Err(GenesisError::InvalidGenesisJson);
            }
            self.pos += 1;
        }

        // Slow path: string contains escape sequences.
        let mut out = String::new();
        push_go_utf8_lossy(&mut out, &self.bytes[start..self.pos]);
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err(GenesisError::InvalidGenesisJson);
            };
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err(GenesisError::InvalidGenesisJson);
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate: pair with immediately following \uXXXX low surrogate if valid.
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + ((u32::from(code) - 0xD800) << 10)
                                        + (u32::from(low) - 0xDC00);
                                    out.push(
                                        char::from_u32(combined)
                                            .unwrap_or(char::REPLACEMENT_CHARACTER),
                                    );
                                } else {
                                    self.pos = saved;
                                    out.push(char::REPLACEMENT_CHARACTER);
                                }
                            } else {
                                out.push(char::REPLACEMENT_CHARACTER);
                            }
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            out.push(char::REPLACEMENT_CHARACTER);
                        } else {
                            out.push(
                                char::from_u32(u32::from(code))
                                    .unwrap_or(char::REPLACEMENT_CHARACTER),
                            );
                        }
                    }
                    _ => return Err(GenesisError::InvalidGenesisJson),
                }
            } else if b < 0x20 {
                return Err(GenesisError::InvalidGenesisJson);
            } else {
                let chunk_start = self.pos;
                while let Some(&c) = self.bytes.get(self.pos) {
                    if c == b'"' || c == b'\\' || c < 0x20 {
                        break;
                    }
                    self.pos += 1;
                }
                push_go_utf8_lossy(&mut out, &self.bytes[chunk_start..self.pos]);
            }
        }
    }

    fn skip_string(&mut self) -> Result<(), GenesisError> {
        self.expect_byte(b'"')?;
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            if b == b'"' {
                return Ok(());
            }
            if b == b'\\' {
                if self.pos >= self.bytes.len() {
                    return Err(GenesisError::InvalidGenesisJson);
                }
                self.pos += 1;
            }
        }
        Err(GenesisError::InvalidGenesisJson)
    }

    fn read_number_token(&mut self) -> Result<&'a str, GenesisError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return Err(GenesisError::InvalidGenesisJson),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(GenesisError::InvalidGenesisJson);
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(GenesisError::InvalidGenesisJson);
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| GenesisError::InvalidGenesisJson)
    }

    /// Iteratively skips an arbitrary JSON value using O(1) Rust call-stack space so depth 10,000
    /// inside unknown fields never overflows the thread stack.
    fn skip_value(&mut self) -> Result<(), GenesisError> {
        enum Frame {
            Object { expect_first: bool },
            Array { expect_first: bool },
        }

        let mut stack: Vec<Frame> = Vec::new();
        loop {
            self.skip_ws();
            let closed_empty = match stack.last_mut() {
                None => false,
                Some(Frame::Object { expect_first }) => {
                    if *expect_first {
                        *expect_first = false;
                        if self.peek() == Some(b'}') {
                            self.pos += 1;
                            stack.pop();
                            true
                        } else {
                            self.skip_string()?;
                            self.skip_ws();
                            self.expect_byte(b':')?;
                            self.skip_ws();
                            false
                        }
                    } else {
                        self.skip_string()?;
                        self.skip_ws();
                        self.expect_byte(b':')?;
                        self.skip_ws();
                        false
                    }
                }
                Some(Frame::Array { expect_first }) if *expect_first => {
                    *expect_first = false;
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        stack.pop();
                        true
                    } else {
                        false
                    }
                }
                Some(Frame::Array { .. }) => false,
            };

            if !closed_empty {
                match self.peek() {
                    Some(b'{') => {
                        self.pos += 1;
                        stack.push(Frame::Object { expect_first: true });
                        continue;
                    }
                    Some(b'[') => {
                        self.pos += 1;
                        stack.push(Frame::Array { expect_first: true });
                        continue;
                    }
                    Some(b'"') => self.skip_string()?,
                    Some(b't') => self.consume_literal(b"true")?,
                    Some(b'f') => self.consume_literal(b"false")?,
                    Some(b'n') => self.consume_literal(b"null")?,
                    Some(b'-' | b'0'..=b'9') => {
                        let _ = self.read_number_token()?;
                    }
                    _ => return Err(GenesisError::InvalidGenesisJson),
                }
            }

            loop {
                let Some(top) = stack.last() else {
                    return Ok(());
                };
                self.skip_ws();
                match (top, self.peek()) {
                    (Frame::Object { .. }, Some(b',')) | (Frame::Array { .. }, Some(b',')) => {
                        self.pos += 1;
                        break;
                    }
                    (Frame::Object { .. }, Some(b'}')) | (Frame::Array { .. }, Some(b']')) => {
                        self.pos += 1;
                        stack.pop();
                    }
                    _ => return Err(GenesisError::InvalidGenesisJson),
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Primitive & domain leaf decoders (exact Go encoding/json semantics)
    // ------------------------------------------------------------------------

    fn decode_u64(&mut self, dst: &mut u64) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        let tok = self.read_number_token()?;
        // Matches Go `strconv.ParseUint(tok, 10, 64)`: rejects `-0`, negatives, floats, overflow.
        *dst = tok
            .parse::<u64>()
            .map_err(|_| GenesisError::InvalidGenesisJson)?;
        Ok(())
    }

    fn decode_u8(&mut self, dst: &mut u8) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        let tok = self.read_number_token()?;
        // Matches Go `strconv.ParseUint(tok, 10, 64)` + `OverflowUint`: rejects `-0`, >255, floats.
        *dst = tok
            .parse::<u8>()
            .map_err(|_| GenesisError::InvalidGenesisJson)?;
        Ok(())
    }

    fn decode_i64(&mut self, dst: &mut i64) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        let tok = self.read_number_token()?;
        // Matches Go `strconv.ParseInt(tok, 10, 64)`: accepts `-0` (-> 0), rejects floats & overflow.
        *dst = tok
            .parse::<i64>()
            .map_err(|_| GenesisError::InvalidGenesisJson)?;
        Ok(())
    }

    fn decode_bool(&mut self, dst: &mut bool) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        match self.peek() {
            Some(b't') => {
                self.consume_literal(b"true")?;
                *dst = true;
                Ok(())
            }
            Some(b'f') => {
                self.consume_literal(b"false")?;
                *dst = false;
                Ok(())
            }
            _ => Err(GenesisError::InvalidGenesisJson),
        }
    }

    fn decode_string(&mut self, dst: &mut String) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        *dst = self.parse_string()?;
        Ok(())
    }

    fn decode_go_string(&mut self, dst: &mut GoString) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        *dst = GoString::from(self.parse_string()?);
        Ok(())
    }

    fn decode_address(&mut self, dst: &mut Address) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        let s = self.parse_string()?;
        *dst = Address::parse(&s).map_err(|_| GenesisError::InvalidGenesisJson)?;
        Ok(())
    }

    fn decode_opt_address(&mut self, dst: &mut Option<Address>) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            self.consume_null()?;
            *dst = None;
            return Ok(());
        }
        let s = self.parse_string()?;
        *dst = Some(Address::parse(&s).map_err(|_| GenesisError::InvalidGenesisJson)?);
        Ok(())
    }

    fn decode_hash(&mut self, dst: &mut Hash) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        let s = self.parse_string()?;
        *dst = Hash::from_hex(&s).map_err(|_| GenesisError::InvalidGenesisJson)?;
        Ok(())
    }

    fn decode_zts(&mut self, dst: &mut ZenonTokenStandard) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        let s = self.parse_string()?;
        *dst = ZenonTokenStandard::parse(&s).map_err(|_| GenesisError::InvalidGenesisJson)?;
        Ok(())
    }

    fn decode_opt_bigint(&mut self, dst: &mut Option<BigInt>) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            self.consume_null()?;
            *dst = None;
            return Ok(());
        }
        let tok = self.read_number_token()?;
        // Matches Go `big.Int.UnmarshalJSON`: accepts base-10 integer literals including `-0` (-> 0),
        // rejects floats (`1.0`, `1e2`), strings, booleans, arrays, objects.
        let digits = tok.strip_prefix('-').unwrap_or(tok);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(GenesisError::InvalidGenesisJson);
        }
        let parsed =
            BigInt::parse_bytes(tok.as_bytes(), 10).ok_or(GenesisError::InvalidGenesisJson)?;
        *dst = Some(parsed);
        Ok(())
    }

    // ------------------------------------------------------------------------
    // Container combinators (strict object/array kinds + Go merge semantics)
    // ------------------------------------------------------------------------

    fn decode_object(
        &mut self,
        mut on_field: impl FnMut(&mut Self, &str) -> Result<(), GenesisError>,
    ) -> Result<(), GenesisError> {
        self.skip_ws();
        self.expect_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            self.skip_ws();
            on_field(self, &key)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(GenesisError::InvalidGenesisJson),
            }
        }
    }

    fn decode_opt_struct_with<T>(
        &mut self,
        dst: &mut Option<T>,
        make_default: fn() -> T,
        decode_fields: fn(&mut Self, &mut T) -> Result<(), GenesisError>,
    ) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            self.consume_null()?;
            *dst = None;
            return Ok(());
        }
        if self.peek() != Some(b'{') {
            return Err(GenesisError::InvalidGenesisJson);
        }
        let inner = dst.get_or_insert_with(make_default);
        decode_fields(self, inner)
    }

    fn decode_opt_struct<T: Default>(
        &mut self,
        dst: &mut Option<T>,
        decode_fields: fn(&mut Self, &mut T) -> Result<(), GenesisError>,
    ) -> Result<(), GenesisError> {
        self.decode_opt_struct_with(dst, T::default, decode_fields)
    }

    fn decode_ptr_slice_with<T>(
        &mut self,
        dst: &mut GoSliceBuf<T>,
        make_default: fn() -> T,
        decode_elem: fn(&mut Self, &mut T) -> Result<(), GenesisError>,
    ) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            self.consume_null()?;
            dst.clear();
            return Ok(());
        }
        self.expect_byte(b'[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            dst.clear();
            return Ok(());
        }
        let mut i = 0usize;
        loop {
            self.skip_ws();
            if i < dst.slots.len() {
                self.decode_opt_struct_with(&mut dst.slots[i], make_default, decode_elem)?;
            } else {
                let mut elem: Option<T> = None;
                self.decode_opt_struct_with(&mut elem, make_default, decode_elem)?;
                dst.slots.push(elem);
            }
            i += 1;
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(GenesisError::InvalidGenesisJson),
            }
        }
        // Mirror Go `v.SetLen(i)`: update logical length without discarding backing-array slots
        // beyond `i`, so a subsequent longer array reuses them unless cleared by `null` or `[]`.
        dst.len = i;
        Ok(())
    }

    fn decode_ptr_slice<T: Default>(
        &mut self,
        dst: &mut GoSliceBuf<T>,
        decode_elem: fn(&mut Self, &mut T) -> Result<(), GenesisError>,
    ) -> Result<(), GenesisError> {
        self.decode_ptr_slice_with(dst, T::default, decode_elem)
    }

    fn decode_balance_list(
        &mut self,
        dst: &mut BTreeMap<ZenonTokenStandard, Option<BigInt>>,
    ) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            self.consume_null()?;
            dst.clear();
            return Ok(());
        }
        self.decode_object(|dec, key| {
            let mut val: Option<BigInt> = None;
            dec.decode_opt_bigint(&mut val)?;
            let zts =
                ZenonTokenStandard::parse(key).map_err(|_| GenesisError::InvalidGenesisJson)?;
            dst.insert(zts, val);
            Ok(())
        })
    }

    // ------------------------------------------------------------------------
    // GenesisConfig schema decoders
    // ------------------------------------------------------------------------

    fn decode_root_genesis_config(
        &mut self,
        dst: &mut GenesisConfigBuf,
    ) -> Result<(), GenesisError> {
        self.skip_ws();
        if self.is_null() {
            return self.consume_null();
        }
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "ChainIdentifier") {
                dec.decode_u64(&mut dst.chain_identifier)
            } else if go_json_key_eq(key, "ExtraData") {
                dec.decode_string(&mut dst.extra_data)
            } else if go_json_key_eq(key, "GenesisTimestampSec") {
                dec.decode_i64(&mut dst.genesis_timestamp_sec)
            } else if go_json_key_eq(key, "SporkAddress") {
                dec.decode_opt_address(&mut dst.spork_address)
            } else if go_json_key_eq(key, "PillarConfig") {
                dec.decode_opt_struct(&mut dst.pillar_config, Self::decode_pillar_contract_config)
            } else if go_json_key_eq(key, "TokenConfig") {
                dec.decode_opt_struct(&mut dst.token_config, Self::decode_token_contract_config)
            } else if go_json_key_eq(key, "PlasmaConfig") {
                dec.decode_opt_struct(&mut dst.plasma_config, Self::decode_plasma_contract_config)
            } else if go_json_key_eq(key, "SwapConfig") {
                dec.decode_opt_struct(&mut dst.swap_config, Self::decode_swap_contract_config)
            } else if go_json_key_eq(key, "SporkConfig") {
                dec.decode_opt_struct(&mut dst.spork_config, Self::decode_spork_config)
            } else if go_json_key_eq(key, "GenesisBlocks") {
                dec.decode_opt_struct(&mut dst.genesis_blocks, Self::decode_genesis_blocks_config)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_pillar_contract_config(
        &mut self,
        dst: &mut PillarContractConfigBuf,
    ) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Pillars") {
                dec.decode_ptr_slice(&mut dst.pillars, Self::decode_pillar_info)
            } else if go_json_key_eq(key, "Delegations") {
                dec.decode_ptr_slice_with(
                    &mut dst.delegations,
                    || DelegationInfo {
                        backer: Address::ZERO,
                        name: GoString::default(),
                    },
                    Self::decode_delegation_info,
                )
            } else if go_json_key_eq(key, "LegacyEntries") {
                dec.decode_ptr_slice_with(
                    &mut dst.legacy_entries,
                    || LegacyPillarEntry {
                        pillar_count: 0,
                        key_id_hash: Hash::ZERO,
                    },
                    Self::decode_legacy_pillar_entry,
                )
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_pillar_info(&mut self, dst: &mut GenesisPillarInfo) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Name") {
                dec.decode_go_string(&mut dst.name)
            } else if go_json_key_eq(key, "BlockProducingAddress") {
                dec.decode_address(&mut dst.block_producing_address)
            } else if go_json_key_eq(key, "RewardWithdrawAddress") {
                dec.decode_address(&mut dst.reward_withdraw_address)
            } else if go_json_key_eq(key, "StakeAddress") {
                dec.decode_address(&mut dst.stake_address)
            } else if go_json_key_eq(key, "Amount") {
                dec.decode_opt_bigint(&mut dst.amount)
            } else if go_json_key_eq(key, "RegistrationTime") {
                dec.decode_i64(&mut dst.registration_time)
            } else if go_json_key_eq(key, "RevokeTime") {
                dec.decode_i64(&mut dst.revoke_time)
            } else if go_json_key_eq(key, "GiveBlockRewardPercentage") {
                dec.decode_u8(&mut dst.give_block_reward_percentage)
            } else if go_json_key_eq(key, "GiveDelegateRewardPercentage") {
                dec.decode_u8(&mut dst.give_delegate_reward_percentage)
            } else if go_json_key_eq(key, "PillarType") {
                dec.decode_u8(&mut dst.pillar_type)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_delegation_info(&mut self, dst: &mut DelegationInfo) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Backer") {
                dec.decode_address(&mut dst.backer)
            } else if go_json_key_eq(key, "Name") {
                dec.decode_go_string(&mut dst.name)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_legacy_pillar_entry(
        &mut self,
        dst: &mut LegacyPillarEntry,
    ) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "pillarCount") {
                dec.decode_u8(&mut dst.pillar_count)
            } else if go_json_key_eq(key, "keyIdHash") {
                dec.decode_hash(&mut dst.key_id_hash)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_token_contract_config(
        &mut self,
        dst: &mut TokenContractConfigBuf,
    ) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Tokens") {
                dec.decode_ptr_slice(&mut dst.tokens, Self::decode_token_info)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_token_info(&mut self, dst: &mut GenesisTokenInfo) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "owner") {
                dec.decode_address(&mut dst.owner)
            } else if go_json_key_eq(key, "tokenName") {
                dec.decode_go_string(&mut dst.token_name)
            } else if go_json_key_eq(key, "tokenSymbol") {
                dec.decode_go_string(&mut dst.token_symbol)
            } else if go_json_key_eq(key, "tokenDomain") {
                dec.decode_go_string(&mut dst.token_domain)
            } else if go_json_key_eq(key, "totalSupply") {
                dec.decode_opt_bigint(&mut dst.total_supply)
            } else if go_json_key_eq(key, "maxSupply") {
                dec.decode_opt_bigint(&mut dst.max_supply)
            } else if go_json_key_eq(key, "decimals") {
                dec.decode_u8(&mut dst.decimals)
            } else if go_json_key_eq(key, "isMintable") {
                dec.decode_bool(&mut dst.is_mintable)
            } else if go_json_key_eq(key, "isBurnable") {
                dec.decode_bool(&mut dst.is_burnable)
            } else if go_json_key_eq(key, "isUtility") {
                dec.decode_bool(&mut dst.is_utility)
            } else if go_json_key_eq(key, "tokenStandard") {
                dec.decode_zts(&mut dst.token_standard)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_plasma_contract_config(
        &mut self,
        dst: &mut PlasmaContractConfigBuf,
    ) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Fusions") {
                dec.decode_ptr_slice(&mut dst.fusions, Self::decode_fusion_info)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_fusion_info(&mut self, dst: &mut GenesisFusionInfo) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "owner") {
                dec.decode_address(&mut dst.owner)
            } else if go_json_key_eq(key, "id") {
                dec.decode_hash(&mut dst.id)
            } else if go_json_key_eq(key, "amount") {
                dec.decode_opt_bigint(&mut dst.amount)
            } else if go_json_key_eq(key, "withdrawHeight") {
                dec.decode_u64(&mut dst.expiration_height)
            } else if go_json_key_eq(key, "beneficiaryAddress") {
                dec.decode_address(&mut dst.beneficiary)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_swap_contract_config(
        &mut self,
        dst: &mut SwapContractConfigBuf,
    ) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Entries") {
                dec.decode_ptr_slice(&mut dst.entries, Self::decode_swap_assets)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_swap_assets(&mut self, dst: &mut GenesisSwapAssets) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "keyIdHash") {
                dec.decode_hash(&mut dst.key_id_hash)
            } else if go_json_key_eq(key, "znn") {
                dec.decode_opt_bigint(&mut dst.znn)
            } else if go_json_key_eq(key, "qsr") {
                dec.decode_opt_bigint(&mut dst.qsr)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_spork_config(&mut self, dst: &mut SporkConfigBuf) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Sporks") {
                dec.decode_ptr_slice_with(
                    &mut dst.sporks,
                    || Spork {
                        id: Hash::ZERO,
                        name: GoString::default(),
                        description: GoString::default(),
                        activated: false,
                        enforcement_height: 0,
                    },
                    Self::decode_spork,
                )
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_spork(&mut self, dst: &mut Spork) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "id") {
                dec.decode_hash(&mut dst.id)
            } else if go_json_key_eq(key, "name") {
                dec.decode_go_string(&mut dst.name)
            } else if go_json_key_eq(key, "description") {
                dec.decode_go_string(&mut dst.description)
            } else if go_json_key_eq(key, "activated") {
                dec.decode_bool(&mut dst.activated)
            } else if go_json_key_eq(key, "enforcementHeight") {
                dec.decode_u64(&mut dst.enforcement_height)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_genesis_blocks_config(
        &mut self,
        dst: &mut GenesisBlocksConfigBuf,
    ) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Blocks") {
                dec.decode_ptr_slice(&mut dst.blocks, Self::decode_genesis_block_config)
            } else {
                dec.skip_value()
            }
        })
    }

    fn decode_genesis_block_config(
        &mut self,
        dst: &mut GenesisBlockConfig,
    ) -> Result<(), GenesisError> {
        self.decode_object(|dec, key| {
            if go_json_key_eq(key, "Address") {
                dec.decode_address(&mut dst.address)
            } else if go_json_key_eq(key, "BalanceList") {
                dec.decode_balance_list(&mut dst.balance_list)
            } else {
                dec.skip_value()
            }
        })
    }
}
