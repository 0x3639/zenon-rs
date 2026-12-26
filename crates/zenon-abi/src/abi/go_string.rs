//! Byte-preserving Go `string` representation for consensus-critical ABI & embedded-contract paths.
//!
//! In Go (`vm/abi/unpack.go`), ABI `string` values decode via `string(bytes)` with NO UTF-8
//! validation: arbitrary raw bytes are accepted on-chain, preserve exact bytes in storage keys,
//! `len()`, and ABI re-packing, and only undergo lossy UTF-8 replacement (`\u{FFFD}` per invalid
//! byte) when formatted for display or serialized to JSON (`encoding/json`).

use std::borrow::Cow;
use std::fmt;

use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::go_json::push_go_utf8_lossy;

/// Converts an arbitrary byte slice to UTF-8 matching Go `utf8.DecodeRuneInString` /
/// `encoding/json` lossy replacement: each invalid UTF-8 byte becomes one `\u{FFFD}`.
pub fn go_utf8_lossy(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => {
            let mut out = String::with_capacity(bytes.len());
            push_go_utf8_lossy(&mut out, bytes);
            Cow::Owned(out)
        }
    }
}

/// The JSON string Go's encoder writes for bytes that are not valid UTF-8. Go escapes each bad
/// byte as `\ufffd` but copies a real U+FFFD as is, so replacing first and encoding after would
/// give other bytes.
fn go_json_string(bytes: &[u8]) -> Result<Box<RawValue>, serde_json::Error> {
    let mut json = String::with_capacity(bytes.len() + 2);
    json.push('"');
    for chunk in bytes.utf8_chunks() {
        let quoted = serde_json::to_string(chunk.valid())?;
        json.push_str(&quoted[1..quoted.len() - 1]);
        for _ in chunk.invalid() {
            json.push_str("\\ufffd");
        }
    }
    json.push('"');
    RawValue::from_string(json)
}

/// Maps each Unicode scalar value with 1:1 simple lowercase matching Go `strings.ToLower`
/// (`strings.Map(unicode.ToLower, s)`): `U+0130` (`İ`) -> `'i'`, `U+03A3` (`Σ`) -> `'σ'` everywhere,
/// and never expands a scalar into multiple code points.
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
            out.push(if lower.next().is_some() { c } else { first });
        }
    }
    out
}

/// Arbitrary-byte Go `string` preserving exact raw bytes on-chain. In JSON every invalid UTF-8
/// byte becomes the escape `\ufffd`, as Go's encoder writes it.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GoString(pub Vec<u8>);

impl GoString {
    #[inline]
    pub const fn new() -> Self {
        Self(Vec::new())
    }
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
    #[inline]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    #[inline]
    pub fn as_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.0)
    }
    #[inline]
    pub fn to_string_lossy(&self) -> Cow<'_, str> {
        go_utf8_lossy(&self.0)
    }
}

impl fmt::Debug for GoString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match std::str::from_utf8(&self.0) {
            Ok(s) => write!(f, "GoString({s:?})"),
            Err(_) => write!(f, "GoString(0x{})", encode_hex(&self.0)),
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
        match self.as_str() {
            Ok(s) => serializer.serialize_str(s),
            Err(_) => go_json_string(&self.0)
                .map_err(S::Error::custom)?
                .serialize(serializer),
        }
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

macro_rules! impl_gostring_eq {
    ($($ty:ty => |$x:ident| $bytes:expr),+ $(,)?) => {
        $(
            impl PartialEq<$ty> for GoString {
                #[inline]
                fn eq(&self, $x: &$ty) -> bool {
                    self.0.as_slice() == $bytes
                }
            }
        )+
    };
}

impl_gostring_eq! {
    &str => |o| o.as_bytes(),
    str => |o| o.as_bytes(),
    String => |o| o.as_bytes(),
    [u8] => |o| o,
    &[u8] => |o| *o,
    Vec<u8> => |o| o.as_slice(),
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
