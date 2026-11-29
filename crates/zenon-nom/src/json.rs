//! Shared JSON base64 helpers and iterative, stack-safe JSON codecs for [`AccountBlockMarshal`].
//!
//! Go's `encoding/json` enforces a nesting limit of `10_000` open delimiters (`{` / `[`),
//! matches struct keys case-insensitively, treats `null` on value fields as a no-op, and
//! merges repeated slice keys element-by-element. The iterative parser here replicates those
//! exact semantics in O(N) time and O(1) Rust call-stack space so deep descendant trees
//! (such as 4,000-4,900 level test fixtures) decode without thread-stack overflow.

use std::fmt;

use serde::de::{DeserializeSeed, SeqAccess, Visitor};
use serde::{Deserializer, Serializer};
use zenon_common::crypto::{decode_base64_go_std, encode_base64_std};
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};

use crate::account_block::{AccountBlock, AccountBlockMarshal, Nonce};
use crate::error::NomError;
use crate::momentum::{DetailedMomentum, Momentum};

/// Maximum open JSON delimiter (`{` / `[`) nesting depth, matching Go `encoding/json`'s
/// `maxNestingDepth = 10000`.
pub const JSON_MAX_NESTING_DEPTH: usize = 10_000;

/// Compares a decoded JSON object key against an ASCII struct field name using Go
/// `encoding/json`'s exact Unicode simple case folding (`bytes.EqualFold` / `unicode.SimpleFold`).
///
/// In Unicode simple case folding, the only non-ASCII code points that fold to ASCII letters
/// are `U+212A` (Kelvin sign `K` -> `k`/`K`) and `U+017F` (Latin small letter long s `ſ` -> `s`/`S`).
#[inline]
pub(crate) fn go_json_key_eq(key: &str, ascii_field: &str) -> bool {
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
/// to Go's `encoding/json` (`utf8.DecodeRune` loop in `unquoteBytes`).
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

/// Serializes raw bytes as standard Base64 string (`""` for empty), matching RPC/copied `data`.
pub(crate) fn serialize_bytes_as_b64_string<S: Serializer>(
    bytes: &[u8],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&encode_base64_std(bytes))
}

/// Serializes raw bytes as `null` when empty or standard Base64 when non-empty,
/// matching Go's `publicKey` and `signature` JSON representation.
pub(crate) fn serialize_bytes_as_nullable_b64<S: Serializer>(
    bytes: &[u8],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if bytes.is_empty() {
        serializer.serialize_none()
    } else {
        serializer.serialize_str(&encode_base64_std(bytes))
    }
}

/// `DeserializeSeed` decoding a Go `[]byte` JSON value into `Vec<u8>`:
/// - `null` clears the slice;
/// - a Base64 string (`""` -> empty) replaces the slice via [`decode_base64_go_std`];
/// - a JSON array of `u8` numbers (`[1, 2, 3]`) merges element-by-element and truncates,
///   matching Go's `encoding/json`.
pub(crate) struct MergeGoJsonBytes<'a>(pub &'a mut Vec<u8>);

impl<'de> DeserializeSeed<'de> for MergeGoJsonBytes<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct BytesVisitor<'a>(&'a mut Vec<u8>);

        impl<'de> Visitor<'de> for BytesVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a base64 string, byte array, or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                self.0.clear();
                Ok(())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
                self.0.clear();
                Ok(())
            }

            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<(), E> {
                if s.is_empty() {
                    self.0.clear();
                } else {
                    *self.0 = decode_base64_go_std(s).map_err(E::custom)?;
                }
                Ok(())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                let mut i = 0usize;
                while let Some(elem) = seq.next_element::<Option<u8>>()? {
                    match elem {
                        Some(b) => {
                            if i < self.0.len() {
                                self.0[i] = b;
                            } else {
                                self.0.push(b);
                            }
                        }
                        None => {
                            if i >= self.0.len() {
                                self.0.push(0);
                            }
                        }
                    }
                    i += 1;
                }
                self.0.truncate(i);
                Ok(())
            }
        }

        deserializer.deserialize_any(BytesVisitor(self.0))
    }
}

/// Cursor over UTF-8 JSON bytes for iterative parsing.
struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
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

    fn expect_byte(&mut self, expected: u8) -> Result<(), NomError> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(NomError::Json(format!(
                "expected '{}' at byte {}, got '{}'",
                expected as char, self.pos, b as char
            ))),
            None => Err(NomError::Json(format!(
                "unexpected end of JSON input, expected '{}'",
                expected as char
            ))),
        }
    }

    fn consume_literal(&mut self, lit: &[u8]) -> Result<(), NomError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(NomError::Json(format!(
                "invalid literal at byte {}",
                self.pos
            )))
        }
    }

    fn try_consume_null(&mut self) -> Result<bool, NomError> {
        if self.peek() == Some(b'n') {
            self.consume_literal(b"null")?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn parse_string(&mut self) -> Result<String, NomError> {
        self.expect_byte(b'"')?;
        let start = self.pos;
        // Fast path: scan for closing quote without escapes.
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
                return Err(NomError::Json(format!(
                    "unescaped control character 0x{b:02x} at byte {}",
                    self.pos
                )));
            }
            self.pos += 1;
        }

        // Slow path: string contains escape sequences.
        let mut out = String::new();
        push_go_utf8_lossy(&mut out, &self.bytes[start..self.pos]);
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err(NomError::Json("unterminated JSON string".into()));
            };
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err(NomError::Json("unterminated escape sequence".into()));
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
                            // High surrogate: check for following \uXXXX low surrogate.
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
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
                                char::from_u32(code as u32).unwrap_or(char::REPLACEMENT_CHARACTER),
                            );
                        }
                    }
                    other => {
                        return Err(NomError::Json(format!(
                            "invalid escape '\\{}' at byte {}",
                            other as char, self.pos
                        )));
                    }
                }
            } else if b < 0x20 {
                return Err(NomError::Json(format!(
                    "unescaped control character 0x{b:02x} at byte {}",
                    self.pos
                )));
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

    fn parse_hex4(&mut self) -> Result<u16, NomError> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| NomError::Json("truncated \\uXXXX escape".into()))?;
        let mut val = 0u16;
        for &b in slice {
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => {
                    return Err(NomError::Json(format!(
                        "invalid hex digit in \\uXXXX escape at byte {}",
                        self.pos
                    )));
                }
            };
            val = (val << 4) | digit;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_u64(&mut self) -> Result<u64, NomError> {
        let start = self.pos;
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(NomError::Json(format!(
                        "leading zero in JSON number at byte {start}"
                    )));
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(NomError::Json(format!(
                    "expected unsigned integer at byte {start}"
                )));
            }
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err(NomError::Json(format!(
                "expected unsigned integer at byte {start}"
            )));
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|e| NomError::Json(e.to_string()))?;
        s.parse::<u64>()
            .map_err(|e| NomError::Json(format!("invalid uint64 at byte {start}: {e}")))
    }

    fn skip_number(&mut self) -> Result<(), NomError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(NomError::Json(format!("invalid number at byte {start}")));
            }
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(NomError::Json(format!(
                    "invalid fraction in number at byte {}",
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
                return Err(NomError::Json(format!(
                    "invalid exponent in number at byte {}",
                    self.pos
                )));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
    }

    fn skip_value(&mut self, delimiter_depth: &mut usize) -> Result<(), NomError> {
        enum SkipContainer {
            Object { expect_first: bool },
            Array { expect_first: bool },
        }

        let mut stack: Vec<SkipContainer> = Vec::new();
        loop {
            self.skip_ws();
            if let Some(top) = stack.last_mut() {
                match top {
                    SkipContainer::Object { expect_first } => {
                        if self.peek() == Some(b'}') {
                            self.pos += 1;
                            *delimiter_depth -= 1;
                            stack.pop();
                            if stack.is_empty() {
                                return Ok(());
                            }
                            continue;
                        }
                        if !*expect_first {
                            self.expect_byte(b',')?;
                            self.skip_ws();
                        }
                        *expect_first = false;
                        let _ = self.parse_string()?;
                        self.skip_ws();
                        self.expect_byte(b':')?;
                        self.skip_ws();
                    }
                    SkipContainer::Array { expect_first } => {
                        if self.peek() == Some(b']') {
                            self.pos += 1;
                            *delimiter_depth -= 1;
                            stack.pop();
                            if stack.is_empty() {
                                return Ok(());
                            }
                            continue;
                        }
                        if !*expect_first {
                            self.expect_byte(b',')?;
                            self.skip_ws();
                        }
                        *expect_first = false;
                    }
                }
            }

            match self.peek() {
                Some(b'{') => {
                    self.pos += 1;
                    *delimiter_depth += 1;
                    if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
                        return Err(NomError::Json("exceeded max depth".into()));
                    }
                    stack.push(SkipContainer::Object { expect_first: true });
                }
                Some(b'[') => {
                    self.pos += 1;
                    *delimiter_depth += 1;
                    if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
                        return Err(NomError::Json("exceeded max depth".into()));
                    }
                    stack.push(SkipContainer::Array { expect_first: true });
                }
                Some(b'"') => {
                    let _ = self.parse_string()?;
                    if stack.is_empty() {
                        return Ok(());
                    }
                }
                Some(b't') => {
                    self.consume_literal(b"true")?;
                    if stack.is_empty() {
                        return Ok(());
                    }
                }
                Some(b'f') => {
                    self.consume_literal(b"false")?;
                    if stack.is_empty() {
                        return Ok(());
                    }
                }
                Some(b'n') => {
                    self.consume_literal(b"null")?;
                    if stack.is_empty() {
                        return Ok(());
                    }
                }
                Some(b'-' | b'0'..=b'9') => {
                    self.skip_number()?;
                    if stack.is_empty() {
                        return Ok(());
                    }
                }
                Some(other) => {
                    return Err(NomError::Json(format!(
                        "unexpected character '{}' at byte {}",
                        other as char, self.pos
                    )));
                }
                None => return Err(NomError::Json("unexpected end of JSON input".into())),
            }
        }
    }

    fn parse_hash_height_into(
        &mut self,
        target: &mut HashHeight,
        delimiter_depth: &mut usize,
    ) -> Result<(), NomError> {
        if self.try_consume_null()? {
            return Ok(());
        }
        self.expect_byte(b'{')?;
        *delimiter_depth += 1;
        if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
            return Err(NomError::Json("exceeded max depth".into()));
        }
        let mut first = true;
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                *delimiter_depth -= 1;
                return Ok(());
            }
            if !first {
                self.expect_byte(b',')?;
                self.skip_ws();
            }
            first = false;
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            self.skip_ws();
            if go_json_key_eq(&key, "hash") {
                if !self.try_consume_null()? {
                    let s = self.parse_string()?;
                    target.hash = Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                }
            } else if go_json_key_eq(&key, "height") {
                if !self.try_consume_null()? {
                    target.height = self.parse_u64()?;
                }
            } else {
                self.skip_value(delimiter_depth)?;
            }
        }
    }

    fn parse_json_bytes_into(
        &mut self,
        target: &mut Vec<u8>,
        delimiter_depth: &mut usize,
    ) -> Result<(), NomError> {
        if self.try_consume_null()? {
            target.clear();
            return Ok(());
        }
        match self.peek() {
            Some(b'"') => {
                let s = self.parse_string()?;
                if s.is_empty() {
                    target.clear();
                } else {
                    *target =
                        decode_base64_go_std(&s).map_err(|e| NomError::Json(e.to_string()))?;
                }
                Ok(())
            }
            Some(b'[') => {
                self.pos += 1;
                *delimiter_depth += 1;
                if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
                    return Err(NomError::Json("exceeded max depth".into()));
                }
                let mut i = 0usize;
                let mut first = true;
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        *delimiter_depth -= 1;
                        target.truncate(i);
                        return Ok(());
                    }
                    if !first {
                        self.expect_byte(b',')?;
                        self.skip_ws();
                    }
                    first = false;
                    if self.try_consume_null()? {
                        if i >= target.len() {
                            target.push(0);
                        }
                    } else {
                        let v = self.parse_u64()?;
                        let b = u8::try_from(v).map_err(|_| {
                            NomError::Json(format!("byte value {v} out of range 0..=255"))
                        })?;
                        if i < target.len() {
                            target[i] = b;
                        } else {
                            target.push(b);
                        }
                    }
                    i += 1;
                }
            }
            Some(other) => Err(NomError::Json(format!(
                "expected base64 string, byte array, or null at byte {}, got '{}'",
                self.pos, other as char
            ))),
            None => Err(NomError::Json(
                "unexpected end of JSON input, expected bytes".into(),
            )),
        }
    }

    fn parse_account_header_into(
        &mut self,
        target: &mut AccountHeader,
        delimiter_depth: &mut usize,
    ) -> Result<(), NomError> {
        if self.try_consume_null()? {
            *target = AccountHeader::default();
            return Ok(());
        }
        self.expect_byte(b'{')?;
        *delimiter_depth += 1;
        if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
            return Err(NomError::Json("exceeded max depth".into()));
        }
        let mut first = true;
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                *delimiter_depth -= 1;
                return Ok(());
            }
            if !first {
                self.expect_byte(b',')?;
                self.skip_ws();
            }
            first = false;
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            self.skip_ws();
            if go_json_key_eq(&key, "address") {
                if !self.try_consume_null()? {
                    let s = self.parse_string()?;
                    target.address =
                        Address::parse(&s).map_err(|e| NomError::Json(e.to_string()))?;
                }
            } else if go_json_key_eq(&key, "hash") {
                if !self.try_consume_null()? {
                    let s = self.parse_string()?;
                    target.hash_height.hash =
                        Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                }
            } else if go_json_key_eq(&key, "height") {
                if !self.try_consume_null()? {
                    target.hash_height.height = self.parse_u64()?;
                }
            } else {
                self.skip_value(delimiter_depth)?;
            }
        }
    }

    fn parse_momentum_content_into(
        &mut self,
        target: &mut Vec<AccountHeader>,
        delimiter_depth: &mut usize,
    ) -> Result<(), NomError> {
        if self.try_consume_null()? {
            target.clear();
            return Ok(());
        }
        self.expect_byte(b'[')?;
        *delimiter_depth += 1;
        if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
            return Err(NomError::Json("exceeded max depth".into()));
        }
        let mut i = 0usize;
        let mut first = true;
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                *delimiter_depth -= 1;
                target.truncate(i);
                return Ok(());
            }
            if !first {
                self.expect_byte(b',')?;
                self.skip_ws();
            }
            first = false;
            if i < target.len() {
                self.parse_account_header_into(&mut target[i], delimiter_depth)?;
            } else {
                let mut hdr = AccountHeader::default();
                self.parse_account_header_into(&mut hdr, delimiter_depth)?;
                target.push(hdr);
            }
            i += 1;
        }
    }

    fn parse_momentum_into(
        &mut self,
        target: &mut Momentum,
        delimiter_depth: &mut usize,
    ) -> Result<(), NomError> {
        if self.try_consume_null()? {
            *target = Momentum::default();
            return Ok(());
        }
        self.expect_byte(b'{')?;
        *delimiter_depth += 1;
        if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
            return Err(NomError::Json("exceeded max depth".into()));
        }
        let mut first = true;
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                *delimiter_depth -= 1;
                return Ok(());
            }
            if !first {
                self.expect_byte(b',')?;
                self.skip_ws();
            }
            first = false;
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            self.skip_ws();
            if go_json_key_eq(&key, "version") {
                if !self.try_consume_null()? {
                    target.version = self.parse_u64()?;
                }
            } else if go_json_key_eq(&key, "chainIdentifier") {
                if !self.try_consume_null()? {
                    target.chain_identifier = self.parse_u64()?;
                }
            } else if go_json_key_eq(&key, "hash") {
                if !self.try_consume_null()? {
                    let s = self.parse_string()?;
                    target.hash = Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                }
            } else if go_json_key_eq(&key, "previousHash") {
                if !self.try_consume_null()? {
                    let s = self.parse_string()?;
                    target.previous_hash =
                        Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                }
            } else if go_json_key_eq(&key, "height") {
                if !self.try_consume_null()? {
                    target.height = self.parse_u64()?;
                }
            } else if go_json_key_eq(&key, "timestamp") {
                if !self.try_consume_null()? {
                    target.timestamp_unix = self.parse_u64()?;
                }
            } else if go_json_key_eq(&key, "data") {
                self.parse_json_bytes_into(&mut target.data, delimiter_depth)?;
            } else if go_json_key_eq(&key, "content") {
                self.parse_momentum_content_into(&mut target.content.0, delimiter_depth)?;
            } else if go_json_key_eq(&key, "changesHash") {
                if !self.try_consume_null()? {
                    let s = self.parse_string()?;
                    target.changes_hash =
                        Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                }
            } else if go_json_key_eq(&key, "publicKey") {
                self.parse_json_bytes_into(&mut target.public_key, delimiter_depth)?;
            } else if go_json_key_eq(&key, "signature") {
                self.parse_json_bytes_into(&mut target.signature, delimiter_depth)?;
            } else if go_json_key_eq(&key, "nextFusionPrice") {
                if !self.try_consume_null()? {
                    target.next_fusion_price = self.parse_u64()?;
                }
            } else if go_json_key_eq(&key, "nextWorkPrice") {
                if !self.try_consume_null()? {
                    target.next_work_price = self.parse_u64()?;
                }
            } else {
                self.skip_value(delimiter_depth)?;
            }
        }
    }

    fn parse_account_block_marshal_into(
        &mut self,
        initial: AccountBlockMarshal,
        delimiter_depth: &mut usize,
    ) -> Result<AccountBlockMarshal, NomError> {
        enum Frame {
            Object {
                block: AccountBlockMarshal,
                expect_first: bool,
            },
            DescArray {
                parent: AccountBlockMarshal,
                index: usize,
                expect_first: bool,
            },
        }

        if self.try_consume_null()? {
            return Ok(AccountBlockMarshal::default());
        }

        self.expect_byte(b'{')?;
        *delimiter_depth += 1;
        if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
            return Err(NomError::Json("exceeded max depth".into()));
        }
        let mut stack: Vec<Frame> = vec![Frame::Object {
            block: initial,
            expect_first: true,
        }];

        loop {
            let Some(top) = stack.last_mut() else {
                unreachable!("stack only becomes empty on return");
            };
            match top {
                Frame::Object {
                    block,
                    expect_first,
                } => {
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        *delimiter_depth -= 1;
                        let Frame::Object {
                            block: finished, ..
                        } = stack.pop().unwrap()
                        else {
                            unreachable!();
                        };
                        match stack.last_mut() {
                            None => return Ok(finished),
                            Some(Frame::DescArray { parent, index, .. }) => {
                                if *index < parent.descendant_blocks.len() {
                                    parent.descendant_blocks[*index] = Some(finished);
                                } else {
                                    parent.descendant_blocks.push(Some(finished));
                                }
                                *index += 1;
                            }
                            Some(Frame::Object { .. }) => unreachable!(),
                        }
                        continue;
                    }

                    if !*expect_first {
                        self.expect_byte(b',')?;
                        self.skip_ws();
                    }
                    *expect_first = false;

                    let key = self.parse_string()?;
                    self.skip_ws();
                    self.expect_byte(b':')?;
                    self.skip_ws();

                    if go_json_key_eq(&key, "version") {
                        if !self.try_consume_null()? {
                            block.version = self.parse_u64()?;
                        }
                    } else if go_json_key_eq(&key, "chainIdentifier") {
                        if !self.try_consume_null()? {
                            block.chain_identifier = self.parse_u64()?;
                        }
                    } else if go_json_key_eq(&key, "blockType") {
                        if !self.try_consume_null()? {
                            block.block_type = self.parse_u64()?;
                        }
                    } else if go_json_key_eq(&key, "hash") {
                        if !self.try_consume_null()? {
                            let s = self.parse_string()?;
                            block.hash =
                                Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                        }
                    } else if go_json_key_eq(&key, "previousHash") {
                        if !self.try_consume_null()? {
                            let s = self.parse_string()?;
                            block.previous_hash =
                                Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                        }
                    } else if go_json_key_eq(&key, "height") {
                        if !self.try_consume_null()? {
                            block.height = self.parse_u64()?;
                        }
                    } else if go_json_key_eq(&key, "momentumAcknowledged") {
                        self.parse_hash_height_into(
                            &mut block.momentum_acknowledged,
                            delimiter_depth,
                        )?;
                    } else if go_json_key_eq(&key, "address") {
                        if !self.try_consume_null()? {
                            let s = self.parse_string()?;
                            block.address =
                                Address::parse(&s).map_err(|e| NomError::Json(e.to_string()))?;
                        }
                    } else if go_json_key_eq(&key, "toAddress") {
                        if !self.try_consume_null()? {
                            let s = self.parse_string()?;
                            block.to_address =
                                Address::parse(&s).map_err(|e| NomError::Json(e.to_string()))?;
                        }
                    } else if go_json_key_eq(&key, "amount") {
                        if !self.try_consume_null()? {
                            block.amount = self.parse_string()?;
                        }
                    } else if go_json_key_eq(&key, "tokenStandard") {
                        if !self.try_consume_null()? {
                            let s = self.parse_string()?;
                            block.token_standard = ZenonTokenStandard::parse(&s)
                                .map_err(|e| NomError::Json(e.to_string()))?;
                        }
                    } else if go_json_key_eq(&key, "fromBlockHash") {
                        if !self.try_consume_null()? {
                            let s = self.parse_string()?;
                            block.from_block_hash =
                                Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                        }
                    } else if go_json_key_eq(&key, "descendantBlocks") {
                        if self.try_consume_null()? {
                            block.descendant_blocks.clear();
                        } else {
                            self.expect_byte(b'[')?;
                            *delimiter_depth += 1;
                            if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
                                return Err(NomError::Json("exceeded max depth".into()));
                            }
                            let Frame::Object { block: parent, .. } = stack.pop().unwrap() else {
                                unreachable!();
                            };
                            stack.push(Frame::DescArray {
                                parent,
                                index: 0,
                                expect_first: true,
                            });
                        }
                    } else if go_json_key_eq(&key, "data") {
                        self.parse_json_bytes_into(&mut block.data, delimiter_depth)?;
                    } else if go_json_key_eq(&key, "fusedPlasma") {
                        if !self.try_consume_null()? {
                            block.fused_plasma = self.parse_u64()?;
                        }
                    } else if go_json_key_eq(&key, "difficulty") {
                        if !self.try_consume_null()? {
                            block.difficulty = self.parse_u64()?;
                        }
                    } else if go_json_key_eq(&key, "nonce") {
                        if !self.try_consume_null()? {
                            block.nonce = self.parse_string()?;
                        }
                    } else if go_json_key_eq(&key, "basePlasma") {
                        if !self.try_consume_null()? {
                            block.base_plasma = self.parse_u64()?;
                        }
                    } else if go_json_key_eq(&key, "usedPlasma") {
                        if !self.try_consume_null()? {
                            block.total_plasma = self.parse_u64()?;
                        }
                    } else if go_json_key_eq(&key, "changesHash") {
                        if !self.try_consume_null()? {
                            let s = self.parse_string()?;
                            block.changes_hash =
                                Hash::from_hex(&s).map_err(|e| NomError::Json(e.to_string()))?;
                        }
                    } else if go_json_key_eq(&key, "publicKey") {
                        self.parse_json_bytes_into(&mut block.public_key, delimiter_depth)?;
                    } else if go_json_key_eq(&key, "signature") {
                        self.parse_json_bytes_into(&mut block.signature, delimiter_depth)?;
                    } else {
                        self.skip_value(delimiter_depth)?;
                    }
                }
                Frame::DescArray {
                    parent,
                    index,
                    expect_first,
                } => {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        *delimiter_depth -= 1;
                        let final_len = *index;
                        let Frame::DescArray { mut parent, .. } = stack.pop().unwrap() else {
                            unreachable!();
                        };
                        parent.descendant_blocks.truncate(final_len);
                        stack.push(Frame::Object {
                            block: parent,
                            expect_first: false,
                        });
                        continue;
                    }

                    if !*expect_first {
                        self.expect_byte(b',')?;
                        self.skip_ws();
                    }
                    *expect_first = false;

                    if self.try_consume_null()? {
                        if *index < parent.descendant_blocks.len() {
                            parent.descendant_blocks[*index] = None;
                        } else {
                            parent.descendant_blocks.push(None);
                        }
                        *index += 1;
                    } else {
                        self.expect_byte(b'{')?;
                        *delimiter_depth += 1;
                        if *delimiter_depth > JSON_MAX_NESTING_DEPTH {
                            return Err(NomError::Json("exceeded max depth".into()));
                        }
                        let existing = if *index < parent.descendant_blocks.len() {
                            parent.descendant_blocks[*index].take().unwrap_or_default()
                        } else {
                            AccountBlockMarshal::default()
                        };
                        stack.push(Frame::Object {
                            block: existing,
                            expect_first: true,
                        });
                    }
                }
            }
        }
    }
}

/// Iteratively parses a JSON byte slice into an [`AccountBlockMarshal`] without recursion.
///
/// Enforces Go's `10_000` open-delimiter nesting limit, Unicode simple case-folding key
/// lookup, `U+FFFD` coercion for invalid UTF-8 bytes and lone surrogates, `null` no-op
/// semantics on value fields, and element-by-element merging for repeated
/// `"descendantBlocks"` keys.
pub(crate) fn parse_account_block_marshal_json(
    input: &[u8],
) -> Result<AccountBlockMarshal, NomError> {
    let mut cur = JsonCursor::new(input);
    cur.skip_ws();
    let mut delimiter_depth = 0usize;
    let block =
        cur.parse_account_block_marshal_into(AccountBlockMarshal::default(), &mut delimiter_depth)?;
    cur.skip_ws();
    if cur.pos != cur.bytes.len() {
        return Err(NomError::Json(format!(
            "trailing characters after JSON value at byte {}",
            cur.pos
        )));
    }
    Ok(block)
}

/// Parses a JSON byte slice into a [`Momentum`] with full Go `encoding/json` parity
/// (including `U+FFFD` replacement for invalid UTF-8 bytes and lone surrogates, Unicode
/// simple case-folding, `[]byte` number arrays, and `10_000`-delimiter nesting bound).
pub(crate) fn parse_momentum_json(input: &[u8]) -> Result<Momentum, NomError> {
    let mut cur = JsonCursor::new(input);
    cur.skip_ws();
    let mut m = Momentum::default();
    let mut delimiter_depth = 0usize;
    cur.parse_momentum_into(&mut m, &mut delimiter_depth)?;
    cur.skip_ws();
    if cur.pos != cur.bytes.len() {
        return Err(NomError::Json(format!(
            "trailing characters after JSON value at byte {}",
            cur.pos
        )));
    }
    Ok(m)
}

/// Parses a JSON byte slice into a [`DetailedMomentum`] iteratively with full Go
/// `encoding/json` parity (including `U+FFFD` replacement for invalid UTF-8 bytes and lone
/// surrogates, Unicode simple case-folding, `[]byte` number arrays, top-level `null`,
/// repeated `"momentum"` merge, and stack-safe nested `AccountBlock` decoding).
pub(crate) fn parse_detailed_momentum_json(input: &[u8]) -> Result<DetailedMomentum, NomError> {
    let mut cur = JsonCursor::new(input);
    cur.skip_ws();
    if cur.try_consume_null()? {
        cur.skip_ws();
        if cur.pos != cur.bytes.len() {
            return Err(NomError::Json(format!(
                "trailing characters after JSON value at byte {}",
                cur.pos
            )));
        }
        return Ok(DetailedMomentum::default());
    }

    cur.expect_byte(b'{')?;
    let mut delimiter_depth = 1usize;
    let mut momentum = Momentum::default();
    let mut account_blocks: Vec<AccountBlock> = Vec::new();
    let mut first = true;
    loop {
        cur.skip_ws();
        if cur.peek() == Some(b'}') {
            cur.pos += 1;
            break;
        }
        if !first {
            cur.expect_byte(b',')?;
            cur.skip_ws();
        }
        first = false;
        let key = cur.parse_string()?;
        cur.skip_ws();
        cur.expect_byte(b':')?;
        cur.skip_ws();
        if go_json_key_eq(&key, "momentum") {
            cur.parse_momentum_into(&mut momentum, &mut delimiter_depth)?;
        } else if go_json_key_eq(&key, "accountBlocks") {
            if cur.try_consume_null()? {
                account_blocks.clear();
            } else {
                cur.expect_byte(b'[')?;
                delimiter_depth += 1;
                if delimiter_depth > JSON_MAX_NESTING_DEPTH {
                    return Err(NomError::Json("exceeded max depth".into()));
                }
                let mut blocks = Vec::new();
                let mut first_elem = true;
                loop {
                    cur.skip_ws();
                    if cur.peek() == Some(b']') {
                        cur.pos += 1;
                        delimiter_depth -= 1;
                        break;
                    }
                    if !first_elem {
                        cur.expect_byte(b',')?;
                        cur.skip_ws();
                    }
                    first_elem = false;
                    let aux = cur.parse_account_block_marshal_into(
                        AccountBlockMarshal::default(),
                        &mut delimiter_depth,
                    )?;
                    aux.check()?;
                    let nonce = Nonce::from_hex(&aux.nonce)?;
                    let mut block = aux.from_nom_marshal_json();
                    block.nonce = nonce;
                    blocks.push(block);
                }
                account_blocks = blocks;
            }
        } else {
            cur.skip_value(&mut delimiter_depth)?;
        }
    }

    cur.skip_ws();
    if cur.pos != cur.bytes.len() {
        return Err(NomError::Json(format!(
            "trailing characters after JSON value at byte {}",
            cur.pos
        )));
    }
    Ok(DetailedMomentum {
        momentum,
        account_blocks,
    })
}

/// Iteratively serializes a [`DetailedMomentum`] to compact JSON bytes without recursion.
pub(crate) fn serialize_detailed_momentum_json(dm: &DetailedMomentum) -> Result<Vec<u8>, NomError> {
    let mom_bytes = serde_json::to_vec(&dm.momentum).map_err(|e| NomError::Json(e.to_string()))?;
    let mut out = Vec::with_capacity(mom_bytes.len() + 64);
    out.extend_from_slice(br#"{"momentum":"#);
    out.extend_from_slice(&mom_bytes);
    out.extend_from_slice(br#","accountBlocks":["#);
    for (i, blk) in dm.account_blocks.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        let wire = blk.to_nom_marshal_json();
        let blk_bytes = serialize_account_block_marshal_json(&wire)?;
        out.extend_from_slice(&blk_bytes);
    }
    out.extend_from_slice(b"]}");
    Ok(out)
}

/// Iteratively serializes an [`AccountBlockMarshal`] tree to compact JSON bytes without recursion.
pub(crate) fn serialize_account_block_marshal_json(
    root: &AccountBlockMarshal,
) -> Result<Vec<u8>, NomError> {
    use std::io::Write as _;

    enum Step<'a> {
        Block(&'a AccountBlockMarshal),
        Null,
        Comma,
        Tail(&'a AccountBlockMarshal),
    }

    let mut out = Vec::with_capacity(512);
    let mut stack: Vec<Step<'_>> = vec![Step::Block(root)];

    while let Some(step) = stack.pop() {
        match step {
            Step::Null => out.extend_from_slice(b"null"),
            Step::Comma => out.push(b','),
            Step::Block(ab) => {
                write!(
                    out,
                    "{{\"version\":{},\"chainIdentifier\":{},\"blockType\":{},\"hash\":\"{}\",\"previousHash\":\"{}\",\"height\":{},\"momentumAcknowledged\":{{\"hash\":\"{}\",\"height\":{}}},\"address\":\"{}\",\"toAddress\":\"{}\",\"amount\":",
                    ab.version,
                    ab.chain_identifier,
                    ab.block_type,
                    ab.hash,
                    ab.previous_hash,
                    ab.height,
                    ab.momentum_acknowledged.hash,
                    ab.momentum_acknowledged.height,
                    ab.address,
                    ab.to_address,
                )
                .map_err(|e| NomError::Json(e.to_string()))?;
                serde_json::to_writer(&mut out, &ab.amount)
                    .map_err(|e| NomError::Json(e.to_string()))?;
                write!(
                    out,
                    ",\"tokenStandard\":\"{}\",\"fromBlockHash\":\"{}\",\"descendantBlocks\":[",
                    ab.token_standard, ab.from_block_hash
                )
                .map_err(|e| NomError::Json(e.to_string()))?;

                stack.push(Step::Tail(ab));
                for (i, child) in ab.descendant_blocks.iter().enumerate().rev() {
                    match child {
                        Some(c) => stack.push(Step::Block(c)),
                        None => stack.push(Step::Null),
                    }
                    if i > 0 {
                        stack.push(Step::Comma);
                    }
                }
            }
            Step::Tail(ab) => {
                let data_b64 = encode_base64_std(&ab.data);
                write!(
                    out,
                    "],\"data\":\"{data_b64}\",\"fusedPlasma\":{},\"difficulty\":{},\"nonce\":",
                    ab.fused_plasma, ab.difficulty
                )
                .map_err(|e| NomError::Json(e.to_string()))?;
                serde_json::to_writer(&mut out, &ab.nonce)
                    .map_err(|e| NomError::Json(e.to_string()))?;
                write!(
                    out,
                    ",\"basePlasma\":{},\"usedPlasma\":{},\"changesHash\":\"{}\",\"publicKey\":",
                    ab.base_plasma, ab.total_plasma, ab.changes_hash
                )
                .map_err(|e| NomError::Json(e.to_string()))?;
                if ab.public_key.is_empty() {
                    out.extend_from_slice(b"null");
                } else {
                    write!(out, "\"{}\"", encode_base64_std(&ab.public_key))
                        .map_err(|e| NomError::Json(e.to_string()))?;
                }
                out.extend_from_slice(b",\"signature\":");
                if ab.signature.is_empty() {
                    out.extend_from_slice(b"null");
                } else {
                    write!(out, "\"{}\"", encode_base64_std(&ab.signature))
                        .map_err(|e| NomError::Json(e.to_string()))?;
                }
                out.push(b'}');
            }
        }
    }
    Ok(out)
}
