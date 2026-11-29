//! Byte-preserving Go `string` representation for consensus-critical ABI & embedded-contract paths.
//!
//! In Go (`vm/abi/unpack.go`), ABI `string` values decode via `string(bytes)` with NO UTF-8
//! validation: arbitrary raw bytes are accepted on-chain, preserve exact bytes in storage keys,
//! `len()`, and ABI re-packing, and only undergo lossy UTF-8 replacement (`\u{FFFD}` per invalid
//! byte) when formatted for display or serialized to JSON (`encoding/json`).

use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Converts an arbitrary byte slice to UTF-8 matching Go `utf8.DecodeRuneInString` /
/// `encoding/json` lossy replacement: each invalid UTF-8 byte is replaced with one U+FFFD
/// (`\u{FFFD}`), rather than WHATWG maximal-subpart grouping.
pub fn go_utf8_lossy(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(mut err) => {
            let mut out = String::with_capacity(bytes.len());
            let mut rest = bytes;
            loop {
                let valid = &rest[..err.valid_up_to()];
                out.push_str(std::str::from_utf8(valid).expect("valid_up_to guarantees UTF-8"));
                out.push('\u{FFFD}');
                rest = &rest[err.valid_up_to() + 1..];
                match std::str::from_utf8(rest) {
                    Ok(tail) => {
                        out.push_str(tail);
                        break;
                    }
                    Err(next_err) => err = next_err,
                }
            }
            Cow::Owned(out)
        }
    }
}

/// Maps each Unicode scalar value with 1:1 simple lowercase matching Go `strings.ToLower`
/// (`strings.Map(unicode.ToLower, s)`):
/// - `U+0130` (`İ`) -> `'i'` (NOT `"i\u{0307}"`)
/// - `U+03A3` (`Σ`) -> `'σ'` everywhere (no word-final `'ς'` special-casing)
/// - Never expands a single scalar value into multiple code points.
pub fn go_strings_to_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else if c == '\u{0130}' {
            out.push('i');
        } else {
            let mut lower = c.to_lowercase();
            let first = lower.next().unwrap_or(c);
            if lower.next().is_some() {
                out.push(c);
            } else {
                out.push(first);
            }
        }
    }
    out
}

/// Arbitrary-byte Go `string` preserving exact raw bytes on-chain while serializing to JSON via
/// Go-compatible lossy UTF-8 replacement (`\u{FFFD}` per invalid byte).
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GoString(pub Vec<u8>);

impl GoString {
    /// Creates an empty `GoString`.
    #[inline]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// Returns the exact raw byte slice (matching Go `[]byte(s)`).
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Consumes `self` and returns the underlying raw byte vector.
    #[inline]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    /// Returns the byte length (matching Go `len(s)`).
    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Reports whether the byte sequence is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Borrows as `&str` if the underlying bytes are valid UTF-8.
    #[inline]
    pub fn as_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.0)
    }

    /// Converts to a UTF-8 string using Go's per-invalid-byte U+FFFD replacement semantics
    /// (matching Go `encoding/json` and `for _, r := range s`).
    #[inline]
    pub fn to_string_lossy(&self) -> Cow<'_, str> {
        go_utf8_lossy(&self.0)
    }
}

impl fmt::Debug for GoString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match std::str::from_utf8(&self.0) {
            Ok(s) => write!(f, "GoString({s:?})"),
            Err(_) => write!(f, "GoString(0x{})", hex::encode(&self.0)),
        }
    }
}

impl fmt::Display for GoString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_lossy())
    }
}

impl Serialize for GoString {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string_lossy())
    }
}

impl<'de> Deserialize<'de> for GoString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let opt = Option::<String>::deserialize(deserializer)?;
        Ok(opt.map_or_else(Self::new, Self::from))
    }
}

impl AsRef<[u8]> for GoString {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<String> for GoString {
    #[inline]
    fn from(s: String) -> Self {
        Self(s.into_bytes())
    }
}

impl From<&str> for GoString {
    #[inline]
    fn from(s: &str) -> Self {
        Self(s.as_bytes().to_vec())
    }
}

impl From<Vec<u8>> for GoString {
    #[inline]
    fn from(b: Vec<u8>) -> Self {
        Self(b)
    }
}

impl From<&[u8]> for GoString {
    #[inline]
    fn from(b: &[u8]) -> Self {
        Self(b.to_vec())
    }
}

impl From<GoString> for Vec<u8> {
    #[inline]
    fn from(s: GoString) -> Self {
        s.0
    }
}

impl PartialEq<&str> for GoString {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.0 == other.as_bytes()
    }
}

impl PartialEq<str> for GoString {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.0 == other.as_bytes()
    }
}

impl PartialEq<String> for GoString {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.0 == other.as_bytes()
    }
}

impl PartialEq<GoString> for &str {
    #[inline]
    fn eq(&self, other: &GoString) -> bool {
        self.as_bytes() == other.0.as_slice()
    }
}

impl PartialEq<GoString> for String {
    #[inline]
    fn eq(&self, other: &GoString) -> bool {
        self.as_bytes() == other.0.as_slice()
    }
}

impl PartialEq<[u8]> for GoString {
    #[inline]
    fn eq(&self, other: &[u8]) -> bool {
        self.0.as_slice() == other
    }
}

impl PartialEq<&[u8]> for GoString {
    #[inline]
    fn eq(&self, other: &&[u8]) -> bool {
        self.0.as_slice() == *other
    }
}

impl PartialEq<Vec<u8>> for GoString {
    #[inline]
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.0 == *other
    }
}
