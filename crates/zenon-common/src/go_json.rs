//! Unified Go 1.27 `encoding/json` v1 compatible iterative scanner, cursor, and slice-reuse
//! decoder (`docs/ARCHITECTURE_UPGRADE_PLAN.md` §3.3, Trap T8, RS-10).
//!
//! Eliminates duplicated hand-rolled JSON scanners across `zenon-nom`, `zenon-genesis`, and
//! `zenon-node` while preserving exact Go `encoding/json` semantics:
//! - Iterative `O(1)` call-stack scanner enforcing `JSON_MAX_NESTING_DEPTH = 10_000`.
//! - Unicode simple case-folding (`bytes.EqualFold` / `unicode.SimpleFold`: ASCII fold plus
//!   `U+212A` `K` -> `'k'` and `U+017F` `ſ` -> `'s'`), with exact-match precedence over folded
//!   match.
//! - `U+FFFD` replacement for invalid raw UTF-8 bytes and unpaired UTF-16 surrogates, while
//!   rejecting unescaped `< 0x20` control bytes.
//! - Strict number validation, `MAX_AMOUNT_DIGITS = 77` cap helper, `-0` accepted for signed
//!   integers/`WireInt` and rejected for unsigned integers.
//! - Duplicate-key last-wins object iteration and Go `[]*T` backing-array slice reuse across
//!   shrink-then-regrow keys ([`GoSliceBuf`]).

#![forbid(unsafe_code)]

use std::fmt;

use crate::encoding::base64::decode_base64;
use crate::math::WireInt;

/// Maximum open JSON delimiter (`{` / `[`) nesting depth, matching Go `encoding/json`'s
/// `maxNestingDepth = 10000` (Trap T8).
pub const JSON_MAX_NESTING_DEPTH: usize = 10_000;

/// Maximum base-10 digits accepted for consensus `Amount` JSON strings (`MaxAmountDigits = 77`).
pub const MAX_AMOUNT_DIGITS: usize = 77;

/// Error returned by the Go-compatible JSON scanner and cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoJsonError {
    /// Empty or whitespace-only JSON input (matches Go `io.EOF`).
    Eof,
    /// Truncated JSON value / container / number up to depth `10_000` (matches Go `io.ErrUnexpectedEOF`).
    UnexpectedEof(String),
    /// Syntactically invalid JSON token, escape, control byte, or trailing garbage.
    Syntax(String),
    /// Container nesting exceeded the limit ([`JSON_MAX_NESTING_DEPTH`] unless the caller gives
    /// one), even if truncated.
    DepthExceeded,
    /// Unexpected JSON value kind for the target Go type (e.g. `[` where `{` expected).
    TypeMismatch(String),
    /// Integer or amount out of range / exceeded length cap / invalid sign.
    NumberOutOfRange(String),
}

impl fmt::Display for GoJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eof => f.write_str("EOF"),
            Self::UnexpectedEof(msg) => write!(f, "unexpected end of JSON input: {msg}"),
            Self::Syntax(msg) => write!(f, "invalid JSON syntax: {msg}"),
            Self::DepthExceeded => f.write_str("exceeded max JSON nesting depth (10000)"),
            Self::TypeMismatch(msg) => write!(f, "JSON type mismatch: {msg}"),
            Self::NumberOutOfRange(msg) => write!(f, "JSON number out of range: {msg}"),
        }
    }
}

impl std::error::Error for GoJsonError {}

/// Compares a decoded JSON object key against an ASCII struct field name using Go
/// `encoding/json`'s exact Unicode simple case folding (`bytes.EqualFold` / `unicode.SimpleFold`).
///
/// The only non-ASCII code points that fold to ASCII letters are `U+212A` (Kelvin sign `K` ->
/// `'k'`) and `U+017F` (Latin small letter long s `ſ` -> `'s'`).
#[inline]
#[must_use]
pub fn go_json_key_eq(key: &str, ascii_field: &str) -> bool {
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

/// Matches a decoded JSON object key against a list of ASCII struct field names using Go
/// `encoding/json`'s exact precedence: exact case-sensitive match wins first, otherwise the
/// first Unicode simple case-folded match.
#[must_use]
pub fn match_go_field(key: &str, fields: &[&str]) -> Option<usize> {
    if let Some(exact) = fields.iter().position(|&f| f == key) {
        return Some(exact);
    }
    fields.iter().position(|&f| go_json_key_eq(key, f))
}

/// Appends raw bytes to `out`, substituting `U+FFFD` for every invalid UTF-8 byte identically
/// to Go's `encoding/json` (`utf8.DecodeRune` loop in `unquoteBytes`).
pub fn push_go_utf8_lossy(out: &mut String, mut bytes: &[u8]) {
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

/// Models a Go `[]*T` slice during `encoding/json` decoding (RS-10) so shrinking a non-empty
/// slice retains previously decoded backing-array slots past `len` for reuse if a later duplicate
/// key regrows the slice, while `null` and `[]` clear the backing array.
#[derive(Debug, Clone)]
pub struct GoSliceBuf<T> {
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

/// The slice with these elements and nothing behind them.
impl<T> From<Vec<T>> for GoSliceBuf<T> {
    fn from(elements: Vec<T>) -> Self {
        Self {
            len: elements.len(),
            slots: elements.into_iter().map(Some).collect(),
        }
    }
}

impl<T> GoSliceBuf<T> {
    /// Clears the backing array (Go `null` or empty `[]` slice assignment).
    #[inline]
    pub fn clear(&mut self) {
        self.slots.clear();
        self.len = 0;
    }

    /// Returns the logical slice length.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the logical slice is empty.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Prepares slot `idx` for in-place element decoding, growing `slots` with `None` if needed.
    #[inline]
    pub fn slot_mut(&mut self, idx: usize) -> &mut Option<T> {
        if idx >= self.slots.len() {
            self.slots.resize_with(idx + 1, || None);
        }
        &mut self.slots[idx]
    }

    /// Sets the logical length after an array occurrence finishes (retaining backing slots `>= new_len`!).
    #[inline]
    pub fn set_len(&mut self, new_len: usize) {
        self.len = new_len;
    }

    /// Materializes the final logical slice, truncating retained backing slots past `len`.
    #[must_use]
    pub fn into_vec(mut self) -> Vec<Option<T>> {
        self.slots.truncate(self.len);
        self.slots
    }

    /// Decodes a JSON array (or `null`) into this Go slice buffer with exact Go backing-array
    /// shrink-then-regrow semantics.
    pub fn merge_array<F>(
        &mut self,
        cursor: &mut JsonCursor<'_>,
        mut decode_elem: F,
    ) -> Result<(), GoJsonError>
    where
        F: FnMut(&mut JsonCursor<'_>, &mut Option<T>) -> Result<(), GoJsonError>,
    {
        cursor.skip_ws();
        if cursor.try_consume_null()? {
            self.clear();
            return Ok(());
        }
        cursor.expect_byte(b'[')?;
        cursor.skip_ws();
        if cursor.peek() == Some(b']') {
            cursor.advance();
            self.clear();
            return Ok(());
        }
        let mut idx = 0usize;
        loop {
            cursor.skip_ws();
            let slot = self.slot_mut(idx);
            decode_elem(cursor, slot)?;
            idx += 1;
            cursor.skip_ws();
            match cursor.peek() {
                Some(b',') => cursor.advance(),
                Some(b']') => {
                    cursor.advance();
                    self.set_len(idx);
                    return Ok(());
                }
                Some(b) => {
                    return Err(GoJsonError::Syntax(format!(
                        "expected ',' or ']' in array, got 0x{b:02x}"
                    )));
                }
                None => return Err(GoJsonError::UnexpectedEof("unterminated array".into())),
            }
        }
    }
}

// ============================================================================
// Phase 1: Exact iterative Go encoding/json/scanner.go state machine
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
    DepthError,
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
    max_depth: usize,
}

impl GoScanner {
    fn new(max_depth: usize) -> Self {
        Self {
            state: StepState::BeginValue,
            end_top: false,
            parse_state: Vec::new(),
            max_depth,
        }
    }

    #[inline]
    fn error(&mut self) -> ScanOp {
        self.state = StepState::Error;
        ScanOp::Error
    }

    #[inline]
    fn push_parse_state(&mut self, ps: ParseState, ok: ScanOp) -> ScanOp {
        self.parse_state.push(ps);
        if self.parse_state.len() <= self.max_depth {
            ok
        } else {
            self.state = StepState::Error;
            ScanOp::DepthError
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
            b'1'..=b'9' => {
                self.state = StepState::One;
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
            ScanOp::BeginLiteral
        } else {
            self.error()
        }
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
        let last = self.parse_state.len() - 1;
        match self.parse_state[last] {
            ParseState::ObjectKey => {
                if c == b':' {
                    self.parse_state[last] = ParseState::ObjectValue;
                    self.state = StepState::BeginValue;
                    ScanOp::ObjectKey
                } else {
                    self.error()
                }
            }
            ParseState::ObjectValue => {
                if c == b',' {
                    self.parse_state[last] = ParseState::ObjectKey;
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
            ScanOp::Continue
        } else if c == b'e' || c == b'E' {
            self.state = StepState::E;
            ScanOp::Continue
        } else {
            self.state_end_value(c)
        }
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
            StepState::Neg => match c {
                b'0' => {
                    self.state = StepState::Zero;
                    ScanOp::Continue
                }
                b'1'..=b'9' => {
                    self.state = StepState::One;
                    ScanOp::Continue
                }
                _ => self.error(),
            },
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
            StepState::T => self.expect_lit(c, b'r', StepState::Tr),
            StepState::Tr => self.expect_lit(c, b'u', StepState::Tru),
            StepState::Tru => self.expect_lit(c, b'e', StepState::EndValue),
            StepState::F => self.expect_lit(c, b'a', StepState::Fa),
            StepState::Fa => self.expect_lit(c, b'l', StepState::Fal),
            StepState::Fal => self.expect_lit(c, b's', StepState::Fals),
            StepState::Fals => self.expect_lit(c, b'e', StepState::EndValue),
            StepState::N => self.expect_lit(c, b'u', StepState::Nu),
            StepState::Nu => self.expect_lit(c, b'l', StepState::Nul),
            StepState::Nul => self.expect_lit(c, b'l', StepState::EndValue),
            StepState::Error => ScanOp::Error,
        }
    }

    #[inline]
    fn expect_lit(&mut self, c: u8, want: u8, next: StepState) -> ScanOp {
        if c == want {
            self.state = next;
            ScanOp::Continue
        } else {
            self.error()
        }
    }

    fn eof(&mut self) -> Result<(), GoJsonError> {
        if self.end_top {
            return Ok(());
        }
        if matches!(
            self.state,
            StepState::EndValue
                | StepState::Zero
                | StepState::One
                | StepState::Dot0
                | StepState::E0
        ) && self.parse_state.is_empty()
        {
            self.end_top = true;
            self.state = StepState::EndTop;
            return Ok(());
        }
        Err(GoJsonError::UnexpectedEof("unexpected EOF".into()))
    }
}

/// Scans the first complete top-level JSON value in `bytes` (matching Go `json.NewDecoder.Decode`),
/// enforcing `JSON_MAX_NESTING_DEPTH = 10_000` and distinguishing [`GoJsonError::Eof`] (empty or
/// whitespace-only input) from [`GoJsonError::UnexpectedEof`] (truncated value) and
/// [`GoJsonError::Syntax`] / [`GoJsonError::DepthExceeded`].
pub fn scan_one_json_value(bytes: &[u8]) -> Result<&[u8], GoJsonError> {
    scan_one_json_value_to_depth(bytes, JSON_MAX_NESTING_DEPTH)
}

/// [`scan_one_json_value`] with its own nesting limit (go-zenon-v1 `jsonx.CheckDepth`).
pub fn scan_one_json_value_to_depth(bytes: &[u8], max_depth: usize) -> Result<&[u8], GoJsonError> {
    let mut scanner = GoScanner::new(max_depth);
    let mut start: Option<usize> = None;
    for (i, &b) in bytes.iter().enumerate() {
        let op = scanner.step(b);
        match op {
            ScanOp::SkipSpace => continue,
            ScanOp::BeginLiteral | ScanOp::BeginObject | ScanOp::BeginArray => {
                if start.is_none() {
                    start = Some(i);
                }
            }
            ScanOp::EndObject | ScanOp::EndArray => {
                if scanner.end_top {
                    return Ok(&bytes[start.unwrap_or(0)..=i]);
                }
            }
            ScanOp::End => {
                return Ok(&bytes[start.unwrap_or(0)..i]);
            }
            ScanOp::DepthError => return Err(GoJsonError::DepthExceeded),
            ScanOp::Error => {
                return Err(GoJsonError::Syntax(format!(
                    "unexpected byte 0x{b:02x} at offset {i}"
                )));
            }
            ScanOp::Continue | ScanOp::ObjectKey | ScanOp::ObjectValue | ScanOp::ArrayValue => {}
        }
    }
    let Some(s) = start else {
        return Err(GoJsonError::Eof);
    };
    scanner.eof()?;
    Ok(&bytes[s..])
}

/// Validates that `bytes` contains exactly one complete top-level JSON value with only optional
/// trailing whitespace (matching Go `json.Unmarshal`), enforcing `JSON_MAX_NESTING_DEPTH = 10_000`
/// and distinguishing [`GoJsonError::Eof`] from [`GoJsonError::UnexpectedEof`].
pub fn validate_json(bytes: &[u8]) -> Result<(), GoJsonError> {
    let mut scanner = GoScanner::new(JSON_MAX_NESTING_DEPTH);
    let mut saw_value = false;
    for (i, &b) in bytes.iter().enumerate() {
        let op = scanner.step(b);
        match op {
            ScanOp::SkipSpace => continue,
            ScanOp::BeginLiteral | ScanOp::BeginObject | ScanOp::BeginArray => {
                saw_value = true;
            }
            ScanOp::End => {
                if !is_space(b) {
                    return Err(GoJsonError::Syntax(format!(
                        "invalid character 0x{b:02x} after top-level value at offset {i}"
                    )));
                }
            }
            ScanOp::DepthError => return Err(GoJsonError::DepthExceeded),
            ScanOp::Error => {
                return Err(GoJsonError::Syntax(format!(
                    "unexpected byte 0x{b:02x} at offset {i}"
                )));
            }
            _ => {}
        }
    }
    if !saw_value {
        return Err(GoJsonError::Eof);
    }
    scanner.eof()?;
    Ok(())
}

// ============================================================================
// Phase 2: Iterative stack-safe JSON cursor (`JsonCursor`)
// ============================================================================

/// Zero-recursion streaming cursor over JSON bytes with Go `encoding/json` decoding semantics.
pub struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    /// Creates a new cursor at byte offset `0`.
    #[inline]
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    /// Current byte offset in the underlying input slice.
    #[inline]
    #[must_use]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    /// Remaining unconsumed bytes.
    #[inline]
    #[must_use]
    pub fn remaining(&self) -> &'a [u8] {
        &self.bytes[self.pos..]
    }

    /// Skips ASCII JSON whitespace (` `, `\t`, `\r`, `\n`).
    #[inline]
    pub fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if is_space(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// Peeks the next byte without advancing.
    #[inline]
    #[must_use]
    pub fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// Advances by 1 byte.
    #[inline]
    pub fn advance(&mut self) {
        if self.pos < self.bytes.len() {
            self.pos += 1;
        }
    }

    /// Consumes `expected` or returns a syntax/incomplete error.
    pub fn expect_byte(&mut self, expected: u8) -> Result<(), GoJsonError> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(GoJsonError::Syntax(format!(
                "expected '{}' at byte {}, got 0x{b:02x}",
                expected as char, self.pos
            ))),
            None => Err(GoJsonError::UnexpectedEof(format!(
                "expected '{}'",
                expected as char
            ))),
        }
    }

    /// If the next token is `null`, consumes it and returns `Ok(true)`.
    pub fn try_consume_null(&mut self) -> Result<bool, GoJsonError> {
        if self.peek() == Some(b'n') {
            if self.bytes.get(self.pos..self.pos + 4) == Some(b"null") {
                self.pos += 4;
                Ok(true)
            } else {
                Err(GoJsonError::Syntax(format!(
                    "invalid literal at byte {}",
                    self.pos
                )))
            }
        } else {
            Ok(false)
        }
    }

    /// Parses a JSON boolean (`true` or `false`).
    pub fn parse_bool(&mut self) -> Result<bool, GoJsonError> {
        self.skip_ws();
        if self.bytes.get(self.pos..self.pos + 4) == Some(b"true") {
            self.pos += 4;
            Ok(true)
        } else if self.bytes.get(self.pos..self.pos + 5) == Some(b"false") {
            self.pos += 5;
            Ok(false)
        } else {
            Err(GoJsonError::TypeMismatch(format!(
                "expected bool at byte {}",
                self.pos
            )))
        }
    }

    /// Parses a JSON string using Go `unquoteBytes` rules:
    /// - Raw `< 0x20` control bytes rejected.
    /// - Invalid raw UTF-8 bytes and unpaired UTF-16 surrogates replaced with `U+FFFD`.
    /// - Valid UTF-16 surrogate pairs (`\uD800..\uDBFF` followed by `\uDC00..\uDFFF`) decoded
    ///   to the combined Unicode scalar value.
    pub fn parse_string(&mut self) -> Result<String, GoJsonError> {
        self.skip_ws();
        self.expect_byte(b'"')?;
        let start = self.pos;
        // Fast path: no escapes.
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'"' {
                let slice = &self.bytes[start..self.pos];
                self.pos += 1;
                return Ok(match std::str::from_utf8(slice) {
                    Ok(s) => s.to_owned(),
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
                return Err(GoJsonError::Syntax(format!(
                    "unescaped control byte 0x{b:02x} at byte {}",
                    self.pos
                )));
            }
            self.pos += 1;
        }

        let mut out = String::new();
        push_go_utf8_lossy(&mut out, &self.bytes[start..self.pos]);
        let mut raw_run_start = self.pos;
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err(GoJsonError::UnexpectedEof("unterminated string".into()));
            };
            if b == b'"' {
                push_go_utf8_lossy(&mut out, &self.bytes[raw_run_start..self.pos]);
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                push_go_utf8_lossy(&mut out, &self.bytes[raw_run_start..self.pos]);
                self.pos += 1;
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err(GoJsonError::UnexpectedEof("unterminated escape".into()));
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let u1 = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&u1) {
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                if let Ok(u2) = self.parse_hex4() {
                                    if (0xDC00..=0xDFFF).contains(&u2) {
                                        let cp = 0x1_0000
                                            + ((u32::from(u1 - 0xD800)) << 10)
                                            + u32::from(u2 - 0xDC00);
                                        out.push(
                                            char::from_u32(cp)
                                                .unwrap_or(char::REPLACEMENT_CHARACTER),
                                        );
                                    } else {
                                        self.pos = saved;
                                        out.push(char::REPLACEMENT_CHARACTER);
                                    }
                                } else {
                                    self.pos = saved;
                                    out.push(char::REPLACEMENT_CHARACTER);
                                }
                            } else {
                                out.push(char::REPLACEMENT_CHARACTER);
                            }
                        } else if (0xDC00..=0xDFFF).contains(&u1) {
                            out.push(char::REPLACEMENT_CHARACTER);
                        } else {
                            out.push(
                                char::from_u32(u32::from(u1))
                                    .unwrap_or(char::REPLACEMENT_CHARACTER),
                            );
                        }
                    }
                    other => {
                        return Err(GoJsonError::Syntax(format!(
                            "invalid string escape '\\{}' at byte {}",
                            other as char,
                            self.pos - 1
                        )));
                    }
                }
                raw_run_start = self.pos;
            } else if b < 0x20 {
                return Err(GoJsonError::Syntax(format!(
                    "unescaped control byte 0x{b:02x} at byte {}",
                    self.pos
                )));
            } else {
                self.pos += 1;
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, GoJsonError> {
        let Some(slice) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err(GoJsonError::UnexpectedEof(
                "truncated \\uXXXX escape".into(),
            ));
        };
        let mut v = 0u16;
        for &b in slice {
            let d = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => {
                    return Err(GoJsonError::Syntax(format!(
                        "invalid hex digit 0x{b:02x} in \\u escape"
                    )));
                }
            };
            v = (v << 4) | d;
        }
        self.pos += 4;
        Ok(v)
    }

    /// Parses a raw RFC 8259 JSON number token and returns its exact ASCII slice.
    pub fn parse_raw_number(&mut self) -> Result<&'a str, GoJsonError> {
        self.skip_ws();
        let start = self.pos;
        let has_neg = if self.peek() == Some(b'-') {
            self.pos += 1;
            true
        } else {
            false
        };
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            None => {
                return Err(GoJsonError::UnexpectedEof(format!(
                    "expected JSON number at byte {start}"
                )));
            }
            _ if has_neg => {
                return Err(GoJsonError::Syntax(format!(
                    "invalid negative JSON number at byte {start}"
                )));
            }
            _ => {
                return Err(GoJsonError::TypeMismatch(format!(
                    "expected JSON number at byte {start}"
                )));
            }
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(GoJsonError::Syntax(format!(
                    "invalid fractional number at byte {}",
                    self.pos
                )));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(GoJsonError::Syntax(format!(
                    "invalid exponent in number at byte {}",
                    self.pos
                )));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .expect("JSON number contains only ASCII bytes");
        Ok(s)
    }

    /// Parses an unsigned `u64` (rejects `-0`, negative values, fractions, and exponents,
    /// matching Go `strconv.ParseUint`).
    pub fn parse_u64(&mut self) -> Result<u64, GoJsonError> {
        let raw = self.parse_raw_number()?;
        if raw.starts_with('-') {
            return Err(GoJsonError::NumberOutOfRange(format!(
                "negative value {raw} for u64"
            )));
        }
        raw.parse::<u64>()
            .map_err(|_| GoJsonError::NumberOutOfRange(format!("invalid u64: {raw}")))
    }

    /// Parses an unsigned `u8` (rejects `-0` and values `> 255`).
    pub fn parse_u8(&mut self) -> Result<u8, GoJsonError> {
        let v = self.parse_u64()?;
        u8::try_from(v).map_err(|_| GoJsonError::NumberOutOfRange(format!("u8 overflow: {v}")))
    }

    /// Parses a signed `i64` (accepts `-0` as `0`, matching Go `strconv.ParseInt`).
    pub fn parse_i64(&mut self) -> Result<i64, GoJsonError> {
        let raw = self.parse_raw_number()?;
        if raw == "-0" {
            return Ok(0);
        }
        raw.parse::<i64>()
            .map_err(|_| GoJsonError::NumberOutOfRange(format!("invalid i64: {raw}")))
    }

    /// Parses a Go `AccountBlockMarshal.Amount` (`Amount string`) JSON field with exact Go
    /// `encoding/json` + `AccountBlockMarshal.Check()` + `common.StringToBigInt` parity:
    ///
    /// - `null` returns `Ok(None)` (Go `encoding/json` no-op on `string` fields).
    /// - Bare JSON numbers (and booleans/arrays/objects) are rejected with
    ///   [`GoJsonError::TypeMismatch`].
    /// - Enforces `raw.len() <= MAX_AMOUNT_DIGITS` (`77` bytes on the **raw decoded string
    ///   including any leading `+`/`-` sign**, matching `chain/nom/account_block.go:686`).
    /// - Converts accepted strings via [`WireInt::from_go_string`] (`0` on empty or unparseable
    ///   non-empty strings when `raw.len() <= 77`).
    pub fn parse_go_amount_string(&mut self) -> Result<Option<WireInt>, GoJsonError> {
        self.skip_ws();
        if self.try_consume_null()? {
            return Ok(None);
        }
        match self.peek() {
            Some(b'"') => {
                let raw = self.parse_string()?;
                if raw.len() > MAX_AMOUNT_DIGITS {
                    return Err(GoJsonError::NumberOutOfRange(format!(
                        "amount string has {} characters, more than max {MAX_AMOUNT_DIGITS}",
                        raw.len()
                    )));
                }
                Ok(Some(WireInt::from_go_string(&raw)))
            }
            None => Err(GoJsonError::UnexpectedEof(
                "expected amount JSON string or null".into(),
            )),
            Some(b) => Err(GoJsonError::TypeMismatch(format!(
                "expected amount JSON string or null at byte {}, got 0x{b:02x}",
                self.pos
            ))),
        }
    }

    /// Strictly parses an unquoted RFC 8259 JSON integer token into a [`WireInt`] (matching Go
    /// `(*big.Int).UnmarshalJSON` for `GenesisConfig` / `PillarDelegation`).
    ///
    /// Rejects quoted strings (`TypeMismatch`), fractions/exponents (`NumberOutOfRange`), and —
    /// when `max_len` is `Some(cap)` — raw tokens whose byte length INCLUDING any leading `-`
    /// sign exceeds `cap`. Accepts `-0` as `0`.
    pub fn parse_wire_int_strict(
        &mut self,
        max_len: Option<usize>,
    ) -> Result<WireInt, GoJsonError> {
        let raw = self.parse_raw_number()?;
        if let Some(cap) = max_len {
            if raw.len() > cap {
                return Err(GoJsonError::NumberOutOfRange(format!(
                    "integer has {} characters, more than max {cap}",
                    raw.len()
                )));
            }
        }
        WireInt::from_dec_str(raw)
            .map_err(|e| GoJsonError::NumberOutOfRange(format!("invalid WireInt {raw:?}: {e}")))
    }

    /// Decodes a Go `[]byte` JSON value into `dst`:
    /// - `null` clears `dst`;
    /// - Base64 string (`""` -> empty) replaces `dst` via Go `StdEncoding` [`decode_base64`];
    /// - JSON `[u8]` array merges element-by-element and truncates to the array length.
    pub fn merge_go_bytes(&mut self, dst: &mut Vec<u8>) -> Result<(), GoJsonError> {
        self.skip_ws();
        if self.try_consume_null()? {
            dst.clear();
            return Ok(());
        }
        match self.peek() {
            Some(b'"') => {
                let s = self.parse_string()?;
                if s.is_empty() {
                    dst.clear();
                } else {
                    *dst = decode_base64(&s)
                        .map_err(|e| GoJsonError::TypeMismatch(format!("invalid base64: {e}")))?;
                }
                Ok(())
            }
            Some(b'[') => {
                self.advance();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.advance();
                    dst.clear();
                    return Ok(());
                }
                let mut i = 0usize;
                loop {
                    self.skip_ws();
                    if self.try_consume_null()? {
                        if i >= dst.len() {
                            dst.push(0);
                        }
                    } else {
                        let byte = self.parse_u8()?;
                        if i < dst.len() {
                            dst[i] = byte;
                        } else {
                            dst.push(byte);
                        }
                    }
                    i += 1;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.advance(),
                        Some(b']') => {
                            self.advance();
                            dst.truncate(i);
                            return Ok(());
                        }
                        Some(b) => {
                            return Err(GoJsonError::Syntax(format!(
                                "expected ',' or ']' in byte array, got 0x{b:02x}"
                            )));
                        }
                        None => {
                            return Err(GoJsonError::UnexpectedEof(
                                "unterminated byte array".into(),
                            ))
                        }
                    }
                }
            }
            _ => Err(GoJsonError::TypeMismatch(format!(
                "expected base64 string, byte array, or null at byte {}",
                self.pos
            ))),
        }
    }

    /// Iteratively invokes `on_field(key, cursor)` for every key/value pair in a JSON object
    /// (preserving Go duplicate-key last-wins ordering). Returns `Ok(false)` on `null`, `Ok(true)`
    /// after consuming `{...}`.
    pub fn for_each_object_field<F>(&mut self, mut on_field: F) -> Result<bool, GoJsonError>
    where
        F: FnMut(&str, &mut Self) -> Result<(), GoJsonError>,
    {
        self.skip_ws();
        if self.try_consume_null()? {
            return Ok(false);
        }
        self.expect_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.advance();
            return Ok(true);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            self.skip_ws();
            on_field(&key, self)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.advance(),
                Some(b'}') => {
                    self.advance();
                    return Ok(true);
                }
                Some(b) => {
                    return Err(GoJsonError::Syntax(format!(
                        "expected ',' or '}}' in object, got 0x{b:02x}"
                    )));
                }
                None => return Err(GoJsonError::UnexpectedEof("unterminated object".into())),
            }
        }
    }

    /// Skips an arbitrary JSON value iteratively using an explicit heap stack capped at
    /// [`JSON_MAX_NESTING_DEPTH`] (`10_000`) — `O(1)` call-stack space.
    pub fn skip_value(&mut self) -> Result<(), GoJsonError> {
        #[derive(Clone, Copy)]
        enum Frame {
            ObjectExpectKeyOrEnd,
            ObjectAfterVal,
            ArrayExpectValOrEnd,
            ArrayAfterVal,
        }

        let mut stack: Vec<Frame> = Vec::new();
        let mut need_value = true;

        loop {
            self.skip_ws();
            if need_value {
                match self.peek() {
                    Some(b'{') => {
                        if stack.len() >= JSON_MAX_NESTING_DEPTH {
                            return Err(GoJsonError::DepthExceeded);
                        }
                        self.advance();
                        stack.push(Frame::ObjectExpectKeyOrEnd);
                        need_value = false;
                    }
                    Some(b'[') => {
                        if stack.len() >= JSON_MAX_NESTING_DEPTH {
                            return Err(GoJsonError::DepthExceeded);
                        }
                        self.advance();
                        stack.push(Frame::ArrayExpectValOrEnd);
                        need_value = false;
                    }
                    Some(b'"') => {
                        let _ = self.parse_string()?;
                        need_value = false;
                    }
                    Some(b't' | b'f') => {
                        let _ = self.parse_bool()?;
                        need_value = false;
                    }
                    Some(b'n') => {
                        if !self.try_consume_null()? {
                            return Err(GoJsonError::Syntax("invalid null".into()));
                        }
                        need_value = false;
                    }
                    Some(b'-' | b'0'..=b'9') => {
                        let _ = self.parse_raw_number()?;
                        need_value = false;
                    }
                    Some(b) => {
                        return Err(GoJsonError::Syntax(format!(
                            "unexpected byte 0x{b:02x} at offset {}",
                            self.pos
                        )));
                    }
                    None => return Err(GoJsonError::UnexpectedEof("expected JSON value".into())),
                }
                if !need_value && stack.is_empty() {
                    return Ok(());
                }
                continue;
            }

            let Some(top) = stack.last_mut() else {
                return Ok(());
            };
            match *top {
                Frame::ObjectExpectKeyOrEnd => {
                    if self.peek() == Some(b'}') {
                        self.advance();
                        stack.pop();
                        if stack.is_empty() {
                            return Ok(());
                        }
                    } else {
                        let _ = self.parse_string()?;
                        self.skip_ws();
                        self.expect_byte(b':')?;
                        *top = Frame::ObjectAfterVal;
                        need_value = true;
                    }
                }
                Frame::ObjectAfterVal => match self.peek() {
                    Some(b',') => {
                        self.advance();
                        self.skip_ws();
                        let _ = self.parse_string()?;
                        self.skip_ws();
                        self.expect_byte(b':')?;
                        need_value = true;
                    }
                    Some(b'}') => {
                        self.advance();
                        stack.pop();
                        if stack.is_empty() {
                            return Ok(());
                        }
                    }
                    Some(b) => {
                        return Err(GoJsonError::Syntax(format!(
                            "expected ',' or '}}' at offset {}, got 0x{b:02x}",
                            self.pos
                        )));
                    }
                    None => return Err(GoJsonError::UnexpectedEof("unterminated object".into())),
                },
                Frame::ArrayExpectValOrEnd => {
                    if self.peek() == Some(b']') {
                        self.advance();
                        stack.pop();
                        if stack.is_empty() {
                            return Ok(());
                        }
                    } else {
                        *top = Frame::ArrayAfterVal;
                        need_value = true;
                    }
                }
                Frame::ArrayAfterVal => match self.peek() {
                    Some(b',') => {
                        self.advance();
                        need_value = true;
                    }
                    Some(b']') => {
                        self.advance();
                        stack.pop();
                        if stack.is_empty() {
                            return Ok(());
                        }
                    }
                    Some(b) => {
                        return Err(GoJsonError::Syntax(format!(
                            "expected ',' or ']' at offset {}, got 0x{b:02x}",
                            self.pos
                        )));
                    }
                    None => return Err(GoJsonError::UnexpectedEof("unterminated array".into())),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_simple_case_folding_kelvin_and_long_s() {
        // U+212A (Kelvin sign K -> 'k') and U+017F (long s ſ -> 's')
        assert!(go_json_key_eq("public\u{212A}ey", "publicKey"));
        assert!(go_json_key_eq("spork\u{017F}", "sporks"));
        assert!(!go_json_key_eq("spork\u{017F}", "spork"));
        // Exact match takes precedence over case-folded match
        assert_eq!(match_go_field("key", &["KEY", "key"]), Some(1));
        assert_eq!(match_go_field("\u{212A}ey", &["KEY", "key"]), Some(0));
    }

    #[test]
    fn utf16_surrogates_and_invalid_utf8_fffd_replacement() {
        // Valid surrogate pair U+1F600 (😀 = \uD83D\uDE00)
        let mut c = JsonCursor::new(br#""\uD83D\uDE00""#);
        assert_eq!(c.parse_string().unwrap(), "\u{1F600}");

        // Lone high surrogate -> U+FFFD
        let mut c2 = JsonCursor::new(br#""a\uD83Db""#);
        assert_eq!(c2.parse_string().unwrap(), "a\u{FFFD}b");

        // Lone low surrogate -> U+FFFD
        let mut c3 = JsonCursor::new(br#""a\uDE00b""#);
        assert_eq!(c3.parse_string().unwrap(), "a\u{FFFD}b");

        // Invalid raw UTF-8 byte -> U+FFFD per invalid byte
        let mut c4 = JsonCursor::new(b"\"a\xff\xfeb\"");
        assert_eq!(c4.parse_string().unwrap(), "a\u{FFFD}\u{FFFD}b");

        // Raw control byte < 0x20 rejected
        let mut c5 = JsonCursor::new(b"\"a\x01b\"");
        assert!(matches!(c5.parse_string(), Err(GoJsonError::Syntax(_))));
    }

    #[test]
    fn scanner_depth_10000_incomplete_vs_exceeded() {
        // Exact depth 10_000 succeeds iteratively without stack overflow!
        let mut ok = vec![b'['; JSON_MAX_NESTING_DEPTH];
        ok.extend(std::iter::repeat_n(b']', JSON_MAX_NESTING_DEPTH));
        assert_eq!(scan_one_json_value(&ok), Ok(ok.as_slice()));
        assert_eq!(validate_json(&ok), Ok(()));

        // Cursor iterative skip_value at depth 10_000 succeeds!
        let mut cur = JsonCursor::new(&ok);
        assert_eq!(cur.skip_value(), Ok(()));

        // Depth 10_001 (even truncated!) -> DepthExceeded
        let too_deep = vec![b'['; JSON_MAX_NESTING_DEPTH + 1];
        assert_eq!(
            scan_one_json_value(&too_deep),
            Err(GoJsonError::DepthExceeded)
        );

        // Empty / whitespace-only inputs -> Eof (distinct from UnexpectedEof!)
        for empty in [b"" as &[u8], b"   ", b"\t\r\n "] {
            assert_eq!(scan_one_json_value(empty), Err(GoJsonError::Eof));
            assert_eq!(validate_json(empty), Err(GoJsonError::Eof));
        }

        // Truncated numbers / containers / strings -> UnexpectedEof
        for trunc in [
            b"-" as &[u8],
            b"1.",
            b"1e",
            b"1e+",
            b"{\"a\":",
            b"\"abc",
            b"tru",
        ] {
            assert!(matches!(
                scan_one_json_value(trunc),
                Err(GoJsonError::UnexpectedEof(_))
            ));
            assert!(matches!(
                validate_json(trunc),
                Err(GoJsonError::UnexpectedEof(_))
            ));
        }

        // Leading-zero negative numbers (`-01`) and positive (`01`) MUST be rejected by the JSON
        // number scanner (RFC 8259 / Go scanner.go `stateNeg` -> `state0`).
        assert!(matches!(validate_json(b"-01"), Err(GoJsonError::Syntax(_))));
        assert!(matches!(
            validate_json(b"[-01]"),
            Err(GoJsonError::Syntax(_))
        ));
        assert!(matches!(
            scan_one_json_value(b"[-01]"),
            Err(GoJsonError::Syntax(_))
        ));
        assert!(matches!(validate_json(b"01"), Err(GoJsonError::Syntax(_))));
        assert!(matches!(
            JsonCursor::new(b"[-01]").skip_value(),
            Err(GoJsonError::Syntax(_))
        ));
        assert_eq!(validate_json(b"-0"), Ok(()));
        assert_eq!(validate_json(b"-0.5"), Ok(()));
        assert_eq!(validate_json(b"-0e1"), Ok(()));

        // Trailing data ignored by scan_one_json_value, rejected by validate_json
        assert_eq!(
            scan_one_json_value(b"{\"a\":1} trailing"),
            Ok(&b"{\"a\":1}"[..])
        );
        assert!(matches!(
            validate_json(b"{\"a\":1} trailing"),
            Err(GoJsonError::Syntax(_))
        ));
    }

    #[test]
    fn duplicate_key_slice_reuse_and_max_amount_digits() {
        // RS-10: Shrink-then-regrow slice reuse across duplicate JSON keys!
        // First key populates [10, 20], second shrinks to [11], third regrows to [12, null] ->
        // slot 1 retains old backing element 20 when element 1 is `null` if caller preserves it,
        // or overwrites cleanly!
        let json = br#"{"xs":[10,20],"xs":[11],"xs":[12,null]}"#;
        let mut cur = JsonCursor::new(json);
        let mut buf: GoSliceBuf<u64> = GoSliceBuf::default();
        cur.for_each_object_field(|k, c| {
            if go_json_key_eq(k, "xs") {
                buf.merge_array(c, |c, slot| {
                    if c.try_consume_null()? {
                        // Go leaves `*T` slot pointing to retained backing element unless set nil;
                        // here verify slot already holds the retained backing value `Some(20)`!
                        Ok(())
                    } else {
                        *slot = Some(c.parse_u64()?);
                        Ok(())
                    }
                })?;
            } else {
                c.skip_value()?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(buf.into_vec(), vec![Some(12), Some(20)]);

        // Go AccountBlockMarshal.Amount (`parse_go_amount_string`):
        // 1. Raw string length <= 77 INCLUDING leading sign (`+`/`-`).
        let d77 = format!("\"{}\"", "9".repeat(MAX_AMOUNT_DIGITS));
        assert!(JsonCursor::new(d77.as_bytes())
            .parse_go_amount_string()
            .unwrap()
            .is_some());

        let plus77 = format!("\"+1{}\"", "0".repeat(MAX_AMOUNT_DIGITS - 2)); // 77 chars
        assert!(JsonCursor::new(plus77.as_bytes())
            .parse_go_amount_string()
            .unwrap()
            .is_some());

        let minus77 = format!("\"-{}\"", "9".repeat(MAX_AMOUNT_DIGITS - 1)); // 77 chars
        assert!(JsonCursor::new(minus77.as_bytes())
            .parse_go_amount_string()
            .unwrap()
            .unwrap()
            .is_negative());

        // "+1" + 76 zeros = 78 chars -> rejected!
        let plus78 = format!("\"+1{}\"", "0".repeat(MAX_AMOUNT_DIGITS - 1));
        assert_eq!(plus78.len(), MAX_AMOUNT_DIGITS + 3); // quotes + 78 bytes
        assert!(matches!(
            JsonCursor::new(plus78.as_bytes()).parse_go_amount_string(),
            Err(GoJsonError::NumberOutOfRange(_))
        ));

        // "-" + 77 digits = 78 chars -> rejected!
        let minus78 = format!("\"-{}\"", "9".repeat(MAX_AMOUNT_DIGITS));
        assert!(matches!(
            JsonCursor::new(minus78.as_bytes()).parse_go_amount_string(),
            Err(GoJsonError::NumberOutOfRange(_))
        ));

        // 78 unsigned digits -> rejected!
        let d78 = format!("\"{}\"", "9".repeat(MAX_AMOUNT_DIGITS + 1));
        assert!(matches!(
            JsonCursor::new(d78.as_bytes()).parse_go_amount_string(),
            Err(GoJsonError::NumberOutOfRange(_))
        ));

        // 2. Bare JSON number MUST be rejected (`Amount` is Go `string`!).
        assert!(matches!(
            JsonCursor::new(b"123").parse_go_amount_string(),
            Err(GoJsonError::TypeMismatch(_))
        ));
        // `null` -> Ok(None) (Go no-op).
        assert_eq!(JsonCursor::new(b"null").parse_go_amount_string(), Ok(None));

        // 3. Go StringToBigInt parity: unparseable/empty string <= 77 chars -> 0; > 77 -> error.
        assert_eq!(
            JsonCursor::new(br#""""#).parse_go_amount_string(),
            Ok(Some(WireInt::ZERO))
        );
        assert_eq!(
            JsonCursor::new(br#""not-a-number""#).parse_go_amount_string(),
            Ok(Some(WireInt::ZERO))
        );
        assert_eq!(
            JsonCursor::new(br#""1_000""#).parse_go_amount_string(),
            Ok(Some(WireInt::ZERO))
        );
        let junk78 = format!("\"{}\"", "a".repeat(MAX_AMOUNT_DIGITS + 1));
        assert!(matches!(
            JsonCursor::new(junk78.as_bytes()).parse_go_amount_string(),
            Err(GoJsonError::NumberOutOfRange(_))
        ));

        // Strict bare JSON integer (`parse_wire_int_strict`):
        assert_eq!(
            JsonCursor::new(b"-0").parse_wire_int_strict(None),
            Ok(WireInt::ZERO)
        );
        assert_eq!(
            JsonCursor::new(b"-42").parse_wire_int_strict(Some(MAX_AMOUNT_DIGITS)),
            Ok(WireInt::from_i64(-42))
        );
        // Raw length INCLUDING `-` sign checked when max_len is Some.
        let bare_minus78 = format!("-{}", "9".repeat(MAX_AMOUNT_DIGITS));
        assert!(matches!(
            JsonCursor::new(bare_minus78.as_bytes()).parse_wire_int_strict(Some(MAX_AMOUNT_DIGITS)),
            Err(GoJsonError::NumberOutOfRange(_))
        ));
        // Quoted strings rejected by strict parser.
        assert!(matches!(
            JsonCursor::new(br#""42""#).parse_wire_int_strict(None),
            Err(GoJsonError::TypeMismatch(_))
        ));
        // Fractions/exponents rejected by strict parser.
        assert!(matches!(
            JsonCursor::new(b"1.5").parse_wire_int_strict(None),
            Err(GoJsonError::NumberOutOfRange(_))
        ));

        let mut neg_zero_i = JsonCursor::new(b"-0");
        assert_eq!(neg_zero_i.parse_i64(), Ok(0));
        let mut neg_zero_u = JsonCursor::new(b"-0");
        assert!(matches!(
            neg_zero_u.parse_u64(),
            Err(GoJsonError::NumberOutOfRange(_))
        ));
    }
}
