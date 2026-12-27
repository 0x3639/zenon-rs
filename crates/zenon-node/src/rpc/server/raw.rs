//! Go `json.RawMessage`-compatible raw JSON values with stack-safe syntax scanning,
//! Go `encoding/json` case-insensitive envelope field matching, and Go `json.Marshal`
//! compatible output (compact + HTML-escaped).
//!
//! `serde_json` enforces a 128-level recursion limit when parsing (including
//! `RawValue`), whereas Go's `encoding/json` scanner accepts up to 10,000 nested
//! delimiters and keeps `json.RawMessage` bytes verbatim. Everything here is iterative
//! so JSON-RPC envelopes, ids, and positional parameters behave exactly like Go.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use zenon_common::go_json::JsonCursor;

use crate::rpc::transport::text::text_of;

/// Maximum open-delimiter nesting depth accepted by Go's `encoding/json` scanner.
pub const MAX_NESTING_DEPTH: usize = 10_000;

/// The JSON literal `null`.
pub(crate) const NULL: &[u8] = b"null";

/// A syntactically valid JSON value stored verbatim (Go `json.RawMessage`).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RawJson(Arc<str>);

impl RawJson {
    /// Validates that `json` holds exactly one JSON value (surrounding whitespace is
    /// trimmed) and stores it verbatim.
    pub fn from_string(json: String) -> Result<Self, String> {
        let value = whole_value(json.as_bytes())?;
        if value.len() == json.len() {
            Ok(Self(Arc::from(json)))
        } else {
            Ok(Self(Arc::from(&json[value])))
        }
    }

    /// Wraps a slice already validated by [`scan_value`].
    pub(crate) fn from_validated(json: &str) -> Self {
        Self(Arc::from(json))
    }

    /// Copies a slice already validated by [`scan_value`]. Each byte that is not UTF-8 becomes
    /// U+FFFD, which is what Go makes of it when it decodes the string around it.
    pub(crate) fn from_bytes(json: &[u8]) -> Self {
        Self(Arc::from(text_of(json)))
    }

    /// JSON `null`.
    pub fn null() -> Self {
        Self(Arc::from("null"))
    }

    /// Serializes `value` with `serde_json` (whose output is always valid JSON).
    pub fn from_serialize<T: Serialize + ?Sized>(value: &T) -> Result<Self, serde_json::Error> {
        serde_json::to_string(value).map(|s| Self(Arc::from(s)))
    }

    /// Returns the raw JSON text.
    pub fn get(&self) -> &str {
        &self.0
    }

    /// Reports whether the value is the JSON literal `null`.
    pub fn is_null(&self) -> bool {
        &*self.0 == "null"
    }

    /// Decodes the raw value into `T` with `serde_json`.
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_str(&self.0)
    }
}

impl fmt::Debug for RawJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for RawJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for RawJson {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let raw = RawValue::from_string(self.0.to_string()).map_err(serde::ser::Error::custom)?;
        raw.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RawJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        Ok(Self(Arc::from(raw.get())))
    }
}

// ---------------------------------------------------------------------------
// Iterative scanner
// ---------------------------------------------------------------------------

#[inline]
pub(crate) fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// Returns the index of the first non-whitespace byte at or after `pos`.
pub(crate) fn skip_ws(b: &[u8], mut pos: usize) -> usize {
    while pos < b.len() && is_ws(b[pos]) {
        pos += 1;
    }
    pos
}

/// Why a text is not a JSON value. The texts are those of Go's `encoding/json`.
#[derive(Debug, PartialEq)]
pub(crate) enum ScanError {
    /// The text ends within the value.
    Eof,
    /// More than [`MAX_NESTING_DEPTH`] open delimiters, of which this one is too many.
    Depth(u8),
    Syntax(String),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eof => f.write_str("unexpected end of JSON input"),
            Self::Depth(c) => write!(f, "invalid character {} exceeded max depth", quote_char(*c)),
            Self::Syntax(text) => f.write_str(text),
        }
    }
}

/// The character with this code in single quotes (`quoteChar`).
fn quote_char(c: u8) -> String {
    let quoted = match c {
        b'\'' => "\\'".to_owned(),
        b'\\' => "\\\\".to_owned(),
        0x07 => "\\a".to_owned(),
        0x08 => "\\b".to_owned(),
        b'\t' => "\\t".to_owned(),
        b'\n' => "\\n".to_owned(),
        0x0b => "\\v".to_owned(),
        0x0c => "\\f".to_owned(),
        b'\r' => "\\r".to_owned(),
        0x00..=0x1f | 0x7f => format!("\\x{c:02x}"),
        0x80..=0xa0 | 0xad => format!("\\u{c:04x}"),
        _ => char::from(c).to_string(),
    };
    format!("'{quoted}'")
}

fn unexpected(b: &[u8], pos: usize, context: &str) -> ScanError {
    match b.get(pos) {
        None => ScanError::Eof,
        Some(&c) => ScanError::Syntax(format!("invalid character {} {context}", quote_char(c))),
    }
}

/// Where the value of a text is that holds exactly one, with nothing but blanks around it. The error
/// is what `json.Unmarshal` says.
pub fn whole_value(json: &[u8]) -> Result<Range<usize>, String> {
    let start = skip_ws(json, 0);
    let end = scan_value(json, start).or_else(|err| match err {
        // Go tries a blank at the end, and complains of it within a number or a literal.
        ScanError::Eof => scan_value(&[json, b" "].concat(), start),
        err => Err(err),
    });
    let end = end.map_err(|err| err.to_string())?;
    match skip_ws(json, end) {
        after if after == json.len() => Ok(start..end),
        after => Err(unexpected(json, after, "after top-level value").to_string()),
    }
}

/// Scans a JSON string starting at the opening quote `b[pos] == b'"'` and returns the
/// index just past the closing quote.
pub(crate) fn scan_string(b: &[u8], mut pos: usize) -> Result<usize, ScanError> {
    debug_assert_eq!(b.get(pos), Some(&b'"'));
    pos += 1;
    loop {
        let Some(&c) = b.get(pos) else {
            return Err(ScanError::Eof);
        };
        match c {
            b'"' => return Ok(pos + 1),
            b'\\' => {
                let Some(&e) = b.get(pos + 1) else {
                    return Err(ScanError::Eof);
                };
                match e {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => pos += 2,
                    b'u' => {
                        for i in 0..4 {
                            match b.get(pos + 2 + i) {
                                Some(h) if h.is_ascii_hexdigit() => {}
                                _ => {
                                    return Err(unexpected(
                                        b,
                                        pos + 2 + i,
                                        "in \\u hexadecimal character escape",
                                    ))
                                }
                            }
                        }
                        pos += 6;
                    }
                    _ => return Err(unexpected(b, pos + 1, "in string escape code")),
                }
            }
            c if c < 0x20 => return Err(unexpected(b, pos, "in string literal")),
            _ => pos += 1,
        }
    }
}

fn scan_number(b: &[u8], mut pos: usize) -> Result<usize, ScanError> {
    if b.get(pos) == Some(&b'-') {
        pos += 1;
    }
    match b.get(pos) {
        Some(b'0') => pos += 1,
        Some(c) if c.is_ascii_digit() => {
            while b.get(pos).is_some_and(u8::is_ascii_digit) {
                pos += 1;
            }
        }
        _ => return Err(unexpected(b, pos, "in numeric literal")),
    }
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        if !b.get(pos).is_some_and(u8::is_ascii_digit) {
            return Err(unexpected(b, pos, "after decimal point in numeric literal"));
        }
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
    }
    if matches!(b.get(pos), Some(b'e' | b'E')) {
        pos += 1;
        if matches!(b.get(pos), Some(b'+' | b'-')) {
            pos += 1;
        }
        if !b.get(pos).is_some_and(u8::is_ascii_digit) {
            return Err(unexpected(b, pos, "in exponent of numeric literal"));
        }
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
    }
    Ok(pos)
}

fn scan_literal(b: &[u8], pos: usize, lit: &[u8]) -> Result<usize, ScanError> {
    for (i, &want) in lit.iter().enumerate() {
        if b.get(pos + i) != Some(&want) {
            let context = format!(
                "in literal {} (expecting {})",
                String::from_utf8_lossy(lit),
                quote_char(want)
            );
            return Err(unexpected(b, pos + i, &context));
        }
    }
    Ok(pos + lit.len())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Object,
    Array,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Value,
    ObjectKeyOrEnd,
    ObjectKey,
    Colon,
    ObjectCommaOrEnd,
    ArrayValueOrEnd,
    ArrayCommaOrEnd,
}

/// Validates exactly one JSON value starting at `start` (which must point at the first
/// non-whitespace byte) and returns the index just past it. Iterative (O(1) call stack)
/// with Go's 10,000-delimiter nesting ceiling.
pub(crate) fn scan_value(b: &[u8], start: usize) -> Result<usize, ScanError> {
    let mut stack: Vec<Container> = Vec::new();
    let mut state = State::Value;
    let mut pos = start;
    loop {
        pos = skip_ws(b, pos);
        match state {
            State::Value | State::ArrayValueOrEnd => {
                if state == State::ArrayValueOrEnd && b.get(pos) == Some(&b']') {
                    stack.pop();
                    pos += 1;
                } else {
                    match b.get(pos) {
                        Some(b'{') => {
                            if stack.len() >= MAX_NESTING_DEPTH {
                                return Err(ScanError::Depth(b'{'));
                            }
                            stack.push(Container::Object);
                            state = State::ObjectKeyOrEnd;
                            pos += 1;
                            continue;
                        }
                        Some(b'[') => {
                            if stack.len() >= MAX_NESTING_DEPTH {
                                return Err(ScanError::Depth(b'['));
                            }
                            stack.push(Container::Array);
                            state = State::ArrayValueOrEnd;
                            pos += 1;
                            continue;
                        }
                        Some(b'"') => pos = scan_string(b, pos)?,
                        Some(b'-' | b'0'..=b'9') => pos = scan_number(b, pos)?,
                        Some(b't') => pos = scan_literal(b, pos, b"true")?,
                        Some(b'f') => pos = scan_literal(b, pos, b"false")?,
                        Some(b'n') => pos = scan_literal(b, pos, b"null")?,
                        _ => return Err(unexpected(b, pos, "looking for beginning of value")),
                    }
                }
            }
            State::ObjectKeyOrEnd | State::ObjectKey => match b.get(pos) {
                Some(b'}') if state == State::ObjectKeyOrEnd => {
                    stack.pop();
                    pos += 1;
                }
                Some(b'"') => {
                    pos = scan_string(b, pos)?;
                    state = State::Colon;
                    continue;
                }
                _ => {
                    return Err(unexpected(
                        b,
                        pos,
                        "looking for beginning of object key string",
                    ))
                }
            },
            State::Colon => {
                if b.get(pos) != Some(&b':') {
                    return Err(unexpected(b, pos, "after object key"));
                }
                pos += 1;
                state = State::Value;
                continue;
            }
            State::ObjectCommaOrEnd => match b.get(pos) {
                Some(b',') => {
                    pos += 1;
                    state = State::ObjectKey;
                    continue;
                }
                Some(b'}') => {
                    stack.pop();
                    pos += 1;
                }
                _ => return Err(unexpected(b, pos, "after object key:value pair")),
            },
            State::ArrayCommaOrEnd => match b.get(pos) {
                Some(b',') => {
                    pos += 1;
                    state = State::Value;
                    continue;
                }
                Some(b']') => {
                    stack.pop();
                    pos += 1;
                }
                _ => return Err(unexpected(b, pos, "after array element")),
            },
        }
        // A complete value (scalar or closed container) ended at `pos`.
        match stack.last() {
            None => return Ok(pos),
            Some(Container::Object) => state = State::ObjectCommaOrEnd,
            Some(Container::Array) => state = State::ArrayCommaOrEnd,
        }
    }
}

/// Whether more than [`MAX_NESTING_DEPTH`] delimiters are open at once before the first value of
/// `b` ends, going by the brackets alone: go-zenon-v1 finds the end of an object or an array that
/// way before it looks at the syntax.
pub(crate) fn exceeds_max_depth(b: &[u8]) -> bool {
    if !matches!(b.first(), Some(b'{' | b'[')) {
        return false;
    }
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for &c in b {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            _ => {}
        }
        if depth == 0 || depth > MAX_NESTING_DEPTH {
            break;
        }
    }
    depth > MAX_NESTING_DEPTH
}

/// The elements of a validated JSON array, as byte ranges. Each is scanned when it is asked for.
pub(crate) struct Elements<'a> {
    raw: &'a [u8],
    /// Offset of the next element, or `None` past the last one.
    next: Option<usize>,
}

impl<'a> Elements<'a> {
    /// `raw` starts with the opening bracket.
    pub(crate) fn new(raw: &'a [u8]) -> Self {
        debug_assert_eq!(raw.first(), Some(&b'['));
        let first = skip_ws(raw, 1);
        Self {
            raw,
            next: raw.get(first).is_some_and(|b| *b != b']').then_some(first),
        }
    }
}

impl Iterator for Elements<'_> {
    type Item = (usize, usize);

    fn next(&mut self) -> Option<Self::Item> {
        let start = self.next.take()?;
        // The array is known to be valid, so this cannot fail.
        let end = scan_value(self.raw, start).ok()?;
        let after = skip_ws(self.raw, end);
        if self.raw.get(after) == Some(&b',') {
            self.next = Some(skip_ws(self.raw, after + 1));
        }
        Some((start, end))
    }
}

/// The elements of a validated JSON array, or `Err(())` if there are more than `limit`, in which
/// case nothing after the first `limit` is read.
pub(crate) fn array_elements(raw: &[u8], limit: usize) -> Result<Vec<(usize, usize)>, ()> {
    let mut elements = Elements::new(raw);
    let found = elements.by_ref().take(limit).collect();
    match elements.next {
        None => Ok(found),
        Some(_) => Err(()),
    }
}

/// Iterates the `(key_slice, value_slice)` members of a validated JSON object in order.
/// `key_slice` includes the surrounding quotes.
pub(crate) fn object_members(raw: &str) -> Vec<(&str, &str)> {
    let b = raw.as_bytes();
    let mut out = Vec::new();
    let mut pos = skip_ws(b, 0);
    if b.get(pos) != Some(&b'{') {
        return out;
    }
    pos = skip_ws(b, pos + 1);
    if b.get(pos) == Some(&b'}') {
        return out;
    }
    loop {
        let Ok(key_end) = scan_string(b, pos) else {
            return out;
        };
        let key = &raw[pos..key_end];
        pos = skip_ws(b, key_end);
        pos = skip_ws(b, pos + 1); // ':'
        let Ok(val_end) = scan_value(b, pos) else {
            return out;
        };
        out.push((key, &raw[pos..val_end]));
        pos = skip_ws(b, val_end);
        match b.get(pos) {
            Some(b',') => pos = skip_ws(b, pos + 1),
            _ => return out,
        }
    }
}

/// The text of a validated JSON string literal, quotes included in `lit`. Unpaired surrogates and
/// each byte that is not UTF-8 become U+FFFD, as in Go.
pub(crate) fn unquote(lit: impl AsRef<[u8]>) -> String {
    JsonCursor::new(lit.as_ref())
        .parse_string()
        .unwrap_or_default()
}

/// Compares a decoded JSON object key against an ASCII struct field name using Go
/// `encoding/json`'s Unicode simple case folding (`U+212A` KELVIN SIGN folds to `k`,
/// `U+017F` LATIN SMALL LETTER LONG S folds to `s`).
pub(crate) fn go_fold_eq(key: &str, ascii_field: &str) -> bool {
    let mut chars = key.chars();
    for want in ascii_field.bytes() {
        let Some(ch) = chars.next() else {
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
    chars.next().is_none()
}

/// Resolves a decoded object key to one of `fields` using Go's rule: an exact match wins,
/// otherwise the first case-insensitive (simple-fold) match.
pub(crate) fn match_field<'a>(key: &str, fields: &[&'a str]) -> Option<&'a str> {
    if let Some(f) = fields.iter().find(|f| **f == key) {
        return Some(f);
    }
    fields.iter().find(|f| go_fold_eq(key, f)).copied()
}

/// Appends validated JSON as Go's `json.Marshal` writes a `json.RawMessage`: without insignificant
/// white space, and with `<`, `>`, `&`, U+2028 and U+2029, which only strings can hold, escaped.
/// Bytes that are not UTF-8 stay as they are.
pub(crate) fn compact_into(out: &mut Vec<u8>, json: &[u8]) {
    let mut in_string = false;
    let mut start = 0;
    let mut pos = 0;
    while let Some(&c) = json.get(pos) {
        let (skipped, written) = match c {
            b'"' => {
                in_string = !in_string;
                (0, "")
            }
            b'\\' => {
                pos += 1;
                (0, "")
            }
            b' ' | b'\t' | b'\n' | b'\r' if !in_string => (1, ""),
            b'<' => (1, "\\u003c"),
            b'>' => (1, "\\u003e"),
            b'&' => (1, "\\u0026"),
            0xE2 if json[pos..].starts_with("\u{2028}".as_bytes()) => (3, "\\u2028"),
            0xE2 if json[pos..].starts_with("\u{2029}".as_bytes()) => (3, "\\u2029"),
            _ => (0, ""),
        };
        if skipped > 0 {
            out.extend_from_slice(&json[start..pos]);
            out.extend_from_slice(written.as_bytes());
            start = pos + skipped;
        }
        pos += skipped.max(1);
    }
    out.extend_from_slice(&json[start..]);
}

/// Counts the bytes [`compact_into`] would make of the serializer output written to it.
///
/// Each write must hold whole characters, which `serde_json` guarantees.
pub(crate) struct GoLenCounter(pub(crate) usize);

impl std::io::Write for GoLenCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        const ESCAPED: usize = "\\u003c".len();
        let ascii = buf.iter().filter(|b| matches!(b, b'<' | b'>' | b'&'));
        let separators = buf
            .windows(3)
            .filter(|w| matches!(w, [0xE2, 0x80, 0xA8 | 0xA9]));
        self.0 += buf.len() + ascii.count() * (ESCAPED - 1) + separators.count() * (ESCAPED - 3);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn go_compact(json: impl AsRef<[u8]>) -> Vec<u8> {
        let mut out = Vec::new();
        compact_into(&mut out, json.as_ref());
        out
    }

    #[test]
    fn go_len_counter_matches_the_compacted_text() {
        let value = serde_json::json!({
            "html": "<b>&amp;</b>",
            "separators": "a\u{2028}b\u{2029}c",
            "plain": ["é", "\u{2030}", "\"\\\n\u{1}", 1, null, true],
        });
        let text = serde_json::to_string(&value).unwrap();
        let mut counter = GoLenCounter(0);
        serde_json::to_writer(&mut counter, &value).unwrap();
        assert_eq!(counter.0, go_compact(&text).len());
        assert_ne!(counter.0, text.len());
    }

    #[test]
    fn scan_accepts_go_valid_values() {
        for ok in [
            "1",
            "-0.5e+10",
            "123456789012345678901234567890",
            "1e2",
            r#""\ud800""#,
            r#"{"a":[1,2,{"b":null}],"c":"\u00e9"}"#,
            "[]",
            "{}",
            "true",
        ] {
            let end = scan_value(ok.as_bytes(), 0).unwrap();
            assert_eq!(end, ok.len(), "{ok}");
        }
    }

    #[test]
    fn scan_rejects_invalid_values() {
        for bad in [
            "01x",
            "[1,]",
            "{\"a\"}",
            "\"\\x\"",
            "tru",
            "[",
            "\"a\u{1}\"",
            "-",
        ] {
            let b = bad.as_bytes();
            let res = scan_value(b, 0);
            assert!(res.is_err() || res.unwrap() != b.len(), "{bad}");
        }
    }

    /// The texts of `json.Unmarshal` in Go 1.26.
    #[test]
    fn a_whole_value_is_one_value() {
        assert_eq!(whole_value(b" {\"a\":1}\n"), Ok(1..8));
        for (json, error) in [
            ("", "unexpected end of JSON input"),
            ("{", "unexpected end of JSON input"),
            ("\"a", "unexpected end of JSON input"),
            ("n", "invalid character ' ' in literal null (expecting 'u')"),
            (
                "[1.",
                "invalid character ' ' after decimal point in numeric literal",
            ),
            ("\"\\", "invalid character ' ' in string escape code"),
            ("1 2", "invalid character '2' after top-level value"),
            (
                "{,}",
                "invalid character ',' looking for beginning of object key string",
            ),
        ] {
            assert_eq!(
                whole_value(json.as_bytes()),
                Err(error.to_owned()),
                "{json}"
            );
        }
    }

    #[test]
    fn scan_depth_limit_matches_go() {
        let ok = format!(
            "{}{}",
            "[".repeat(MAX_NESTING_DEPTH),
            "]".repeat(MAX_NESTING_DEPTH)
        );
        assert_eq!(scan_value(ok.as_bytes(), 0).unwrap(), ok.len());
        let deep = format!(
            "{}{}",
            "[".repeat(MAX_NESTING_DEPTH + 1),
            "]".repeat(MAX_NESTING_DEPTH + 1)
        );
        assert_eq!(
            scan_value(deep.as_bytes(), 0).unwrap_err(),
            ScanError::Depth(b'[')
        );
    }

    #[test]
    fn unquote_matches_go() {
        assert_eq!(unquote(r#""a\u0062c""#), "abc");
        assert_eq!(unquote(r#""\ud83d\ude00""#), "\u{1F600}");
        assert_eq!(unquote(r#""\ud800x""#), "\u{FFFD}x");
    }

    #[test]
    fn fold_matching_prefers_exact() {
        assert!(go_fold_eq("JSONRPC", "jsonrpc"));
        assert!(go_fold_eq("Method", "method"));
        assert!(go_fold_eq("\u{017F}ubscription", "subscription"));
        assert!(!go_fold_eq("methods", "method"));
        assert_eq!(match_field("ID", &["id", "method"]), Some("id"));
    }

    #[test]
    fn compact_escapes_html_like_go() {
        assert_eq!(
            go_compact("{ \"a\" : \"<b>&\u{2028}\" , \"c\":[1, 2] }"),
            br#"{"a":"\u003cb\u003e\u0026\u2028","c":[1,2]}"#
        );
        assert_eq!(go_compact(r#""\"<""#), br#""\"\u003c""#);
        assert_eq!(go_compact("\"\\\\\" "), b"\"\\\\\"");
        assert_eq!(go_compact(b"\"\xff\xe2\x80\" "), b"\"\xff\xe2\x80\"");
    }
}
