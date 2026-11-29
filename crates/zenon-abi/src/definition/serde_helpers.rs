//! Go-compatible JSON serde helpers for `BigInt` (decimal string vs raw JSON number)
//! and `Vec<u8>` (standard base64).

use num_bigint::BigInt;
use serde::{Deserialize, Deserializer, Serializer};
use serde_json::value::RawValue;
use zenon_common::bytes::string_to_big_int;
use zenon_common::crypto::{decode_base64_go_std, encode_base64_std};

/// Serializes a `BigInt` as a base-10 decimal JSON string (`"*Marshal"` structs).
pub mod bigint_string {
    use super::*;

    pub fn serialize<S: Serializer>(val: &BigInt, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&val.to_string())
    }

    /// Lenient parse matching Go `common.StringToBigInt` (empty or invalid -> `0`).
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BigInt, D::Error> {
        let opt: Option<String> = Option::deserialize(deserializer)?;
        Ok(opt.as_deref().map_or(BigInt::ZERO, string_to_big_int))
    }
}

/// Strict base-10 decimal string codec for `PtlcInfo.Amount` (`vm/embedded/definition/ptlc.go:215`).
///
/// Matches Go `new(big.Int).SetString(s, 10)`: optional leading `+` or `-` followed by one or more
/// ASCII decimal digits only (rejecting underscores, whitespace, and empty strings).
pub mod bigint_string_strict {
    use super::*;

    pub fn serialize<S: Serializer>(val: &BigInt, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&val.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BigInt, D::Error> {
        let s = String::deserialize(deserializer)?;
        let digits = s
            .strip_prefix('+')
            .or_else(|| s.strip_prefix('-'))
            .unwrap_or(&s);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(serde::de::Error::custom(format!("invalid amount {s:?}")));
        }
        BigInt::parse_bytes(s.as_bytes(), 10)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid amount {s:?}")))
    }
}

/// Serializes/deserializes a `BigInt` as an unquoted arbitrary-precision JSON number, matching
/// Go's default `*big.Int` JSON encoding on structs without a `*Marshal` wrapper.
pub mod bigint_number {
    use super::*;

    pub fn serialize<S: Serializer>(val: &BigInt, serializer: S) -> Result<S::Ok, S::Error> {
        let raw = RawValue::from_string(val.to_string()).map_err(serde::ser::Error::custom)?;
        serde::Serialize::serialize(&raw, serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BigInt, D::Error> {
        let raw: Box<RawValue> = Deserialize::deserialize(deserializer)?;
        let trimmed = raw.get().trim();
        if trimmed == "null" {
            return Ok(BigInt::ZERO);
        }
        if trimmed.starts_with('"') {
            return Err(serde::de::Error::custom(format!(
                "BigInt JSON field must be an unquoted integer, got string: {trimmed}"
            )));
        }
        let check = trimmed.strip_prefix('-').unwrap_or(trimmed);
        if check.is_empty() || !check.bytes().all(|b| b.is_ascii_digit()) {
            return Err(serde::de::Error::custom(format!(
                "invalid BigInt JSON value: {trimmed}"
            )));
        }
        BigInt::parse_bytes(trimmed.as_bytes(), 10).ok_or_else(|| {
            serde::de::Error::custom(format!("invalid BigInt JSON value: {trimmed}"))
        })
    }
}

/// Standard base64 JSON codec for `Vec<u8>`, matching Go `encoding/json` for `[]byte`
/// (serializes as standard base64 string; deserializes `null`, standard base64 strings, or JSON
/// byte arrays `[1, 2, 3]`).
pub mod bytes_base64 {
    use std::fmt;

    use serde::de::{SeqAccess, Visitor};

    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode_base64_std(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        struct BytesVisitor;

        impl<'de> Visitor<'de> for BytesVisitor {
            type Value = Vec<u8>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a base64 string, byte array, or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                decode_base64_go_std(v).map_err(E::custom)
            }

            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                Ok(v.to_vec())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(byte) = seq.next_element::<u8>()? {
                    out.push(byte);
                }
                Ok(out)
            }
        }

        deserializer.deserialize_any(BytesVisitor)
    }
}
