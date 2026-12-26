//! Go `json.RawMessage`-compatible raw JSON values with stack-safe syntax scanning,
//! Go `encoding/json` case-insensitive envelope field matching, and Go `json.Marshal`
//! compatible output (compact + HTML-escaped).
//!
//! `serde_json` enforces a 128-level recursion limit when parsing (including
//! `RawValue`), whereas Go's `encoding/json` scanner accepts up to 10,000 nested
//! delimiters and keeps `json.RawMessage` bytes verbatim. Everything here is iterative
//! so JSON-RPC envelopes, ids, and positional parameters behave exactly like Go.

use std::fmt;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

/// Maximum open-delimiter nesting depth accepted by Go's `encoding/json` scanner.
pub const MAX_NESTING_DEPTH: usize = 10_000;

/// A syntactically valid JSON value stored verbatim (Go `json.RawMessage`).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RawJson(Arc<str>);

impl RawJson {
    /// Validates that `json` holds exactly one JSON value (surrounding whitespace is
    /// trimmed) and stores it verbatim.
    pub fn from_string(json: String) -> Result<Self, String> {
        let bytes = json.as_bytes();
        let start = skip_ws(bytes, 0);
        let end = scan_value(bytes, start)?;
        if skip_ws(bytes, end) != bytes.len() {
            return Err(format!(
                "invalid character '{}' after top-level value",
                char::from(bytes[skip_ws(bytes, end)])
            ));
        }
        if start == 0 && end == bytes.len() {
            Ok(Self(Arc::from(json)))
        } else {
            Ok(Self(Arc::from(&json[start..end])))
        }
    }

    /// Wraps a slice already validated by [`scan_value`].
    pub(crate) fn from_validated(json: &str) -> Self {
        Self(Arc::from(json))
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

fn describe(b: &[u8], pos: usize, context: &str) -> String {
    match b.get(pos) {
        None => "unexpected end of JSON input".to_owned(),
        Some(&c) if c.is_ascii_graphic() || c == b' ' => {
            format!("invalid character '{}' {context}", char::from(c))
        }
        Some(&c) => format!("invalid character {c:#04x} {context}"),
    }
}

/// Scans a JSON string starting at the opening quote `b[pos] == b'"'` and returns the
/// index just past the closing quote.
pub(crate) fn scan_string(b: &[u8], mut pos: usize) -> Result<usize, String> {
    debug_assert_eq!(b.get(pos), Some(&b'"'));
    pos += 1;
    loop {
        let Some(&c) = b.get(pos) else {
            return Err("unexpected end of JSON input".to_owned());
        };
        match c {
            b'"' => return Ok(pos + 1),
            b'\\' => {
                let Some(&e) = b.get(pos + 1) else {
                    return Err("unexpected end of JSON input".to_owned());
                };
                match e {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => pos += 2,
                    b'u' => {
                        for i in 0..4 {
                            match b.get(pos + 2 + i) {
                                Some(h) if h.is_ascii_hexdigit() => {}
                                _ => {
                                    return Err(describe(
                                        b,
                                        pos + 2 + i,
                                        "in \\u hexadecimal character escape",
                                    ))
                                }
                            }
                        }
                        pos += 6;
                    }
                    _ => return Err(describe(b, pos + 1, "in string escape code")),
                }
            }
            c if c < 0x20 => return Err(describe(b, pos, "in string literal")),
            _ => pos += 1,
        }
    }
}

fn scan_number(b: &[u8], mut pos: usize) -> Result<usize, String> {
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
        _ => return Err(describe(b, pos, "in numeric literal")),
    }
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        if !b.get(pos).is_some_and(u8::is_ascii_digit) {
            return Err(describe(b, pos, "after decimal point in numeric literal"));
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
            return Err(describe(b, pos, "in exponent of numeric literal"));
        }
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
    }
    Ok(pos)
}

fn scan_literal(b: &[u8], pos: usize, lit: &[u8]) -> Result<usize, String> {
    for (i, &want) in lit.iter().enumerate() {
        if b.get(pos + i) != Some(&want) {
            return Err(describe(b, pos + i, "in literal"));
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
pub(crate) fn scan_value(b: &[u8], start: usize) -> Result<usize, String> {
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
                                return Err("exceeded max depth".to_owned());
                            }
                            stack.push(Container::Object);
                            state = State::ObjectKeyOrEnd;
                            pos += 1;
                            continue;
                        }
                        Some(b'[') => {
                            if stack.len() >= MAX_NESTING_DEPTH {
                                return Err("exceeded max depth".to_owned());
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
                        _ => return Err(describe(b, pos, "looking for beginning of value")),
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
                    return Err(describe(
                        b,
                        pos,
                        "looking for beginning of object key string",
                    ))
                }
            },
            State::Colon => {
                if b.get(pos) != Some(&b':') {
                    return Err(describe(b, pos, "after object key"));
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
                _ => return Err(describe(b, pos, "after object key:value pair")),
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
                _ => return Err(describe(b, pos, "after array element")),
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

/// Validates `body` and returns the first JSON value it contains (Go `json.Decoder.Decode`
/// semantics: trailing bytes after the first value are ignored). Returns `Ok(None)` when
/// `body` holds only whitespace (EOF).
pub(crate) fn first_json_value(body: &[u8]) -> Result<Option<&[u8]>, String> {
    let start = skip_ws(body, 0);
    if start == body.len() {
        return Ok(None);
    }
    let end = scan_value(body, start)?;
    Ok(Some(&body[start..end]))
}

/// Splits the elements of a validated JSON array (`raw` starts with `[`), returning each
/// element's byte range. Stops early with `Err(())` when more than `limit` elements exist.
pub(crate) fn array_elements(raw: &[u8], limit: usize) -> Result<Vec<(usize, usize)>, ()> {
    let mut out = Vec::new();
    let mut pos = skip_ws(raw, 0);
    debug_assert_eq!(raw.get(pos), Some(&b'['));
    pos = skip_ws(raw, pos + 1);
    if raw.get(pos) == Some(&b']') {
        return Ok(out);
    }
    loop {
        if out.len() == limit {
            return Err(());
        }
        // `raw` is validated, so scanning cannot fail here.
        let end = scan_value(raw, pos).map_err(|_| ())?;
        out.push((pos, end));
        pos = skip_ws(raw, end);
        match raw.get(pos) {
            Some(b',') => pos = skip_ws(raw, pos + 1),
            _ => return Ok(out),
        }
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

/// Decodes a validated JSON string literal (including quotes) into a Rust `String`,
/// replacing invalid surrogate escapes with U+FFFD exactly like Go's `unquote`.
pub(crate) fn unquote(lit: &str) -> String {
    let b = lit.as_bytes();
    let inner = &lit[1..lit.len() - 1];
    if !inner.contains('\\') {
        return inner.to_owned();
    }
    let mut out = String::with_capacity(inner.len());
    let mut i = 1;
    let end = b.len() - 1;
    while i < end {
        if b[i] != b'\\' {
            // Copy one UTF-8 character.
            let ch_len = utf8_len(b[i]);
            out.push_str(&lit[i..(i + ch_len).min(end)]);
            i += ch_len;
            continue;
        }
        let e = b[i + 1];
        i += 2;
        match e {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'/' => out.push('/'),
            b'b' => out.push('\u{8}'),
            b'f' => out.push('\u{c}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => {
                let hi = hex4(&b[i..i + 4]);
                i += 4;
                if (0xD800..0xDC00).contains(&hi) {
                    if b.get(i) == Some(&b'\\') && b.get(i + 1) == Some(&b'u') && i + 6 <= end {
                        let lo = hex4(&b[i + 2..i + 6]);
                        if (0xDC00..0xE000).contains(&lo) {
                            let cp = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                            out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                            i += 6;
                            continue;
                        }
                    }
                    out.push('\u{FFFD}');
                } else {
                    out.push(char::from_u32(hi).unwrap_or('\u{FFFD}'));
                }
            }
            _ => out.push('\u{FFFD}'),
        }
    }
    out
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    }
}

fn hex4(h: &[u8]) -> u32 {
    h.iter().fold(0u32, |acc, &c| {
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => 0,
        };
        (acc << 4) | u32::from(d)
    })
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

/// Rewrites validated JSON exactly as Go's `json.Marshal` emits embedded
/// `json.RawMessage` values: insignificant whitespace removed, and `<`, `>`, `&`,
/// U+2028, U+2029 inside strings escaped as `\u003c`, `\u003e`, `\u0026`, `\u2028`,
/// `\u2029`.
pub(crate) fn go_compact(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut in_string = false;
    let mut chars = json.chars();
    while let Some(c) = chars.next() {
        if in_string {
            match c {
                '\\' => {
                    out.push('\\');
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                }
                '"' => {
                    out.push('"');
                    in_string = false;
                }
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '&' => out.push_str("\\u0026"),
                '\u{2028}' => out.push_str("\\u2028"),
                '\u{2029}' => out.push_str("\\u2029"),
                _ => out.push(c),
            }
        } else {
            match c {
                ' ' | '\t' | '\n' | '\r' => {}
                '"' => {
                    out.push('"');
                    in_string = true;
                }
                _ => out.push(c),
            }
        }
    }
    out
}

/// Counts the bytes [`go_compact`] would make of the serializer output written to it.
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
            "exceeded max depth"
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
            r#"{"a":"\u003cb\u003e\u0026\u2028","c":[1,2]}"#
        );
        assert_eq!(go_compact(r#""\"<""#), r#""\"\u003c""#);
    }
}
