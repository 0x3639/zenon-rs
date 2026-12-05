//! 32-byte SHA3-256 `Hash` type with hex, JSON, Protobuf, and RLP codecs.
//!
//! 1:1 port of Go `common/types/hash.go` and `common/types/hash_deproto_test.go`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::crypto;
use crate::encoding::hex::{decode_hex_exact, encode_hex_stack};
use crate::rlp::{self, RlpError};

use super::proto::HashProto;
use super::TypeError;

/// Byte length of a [`Hash`].
pub const HASH_SIZE: usize = 32;

/// 32-byte SHA3-256 digest used for account blocks, momentums, data hashes, and spork IDs.
///
/// Rendered as 64 bare lowercase hexadecimal characters with no `0x` prefix.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hash(pub [u8; HASH_SIZE]);

/// All-zero `Hash` sentinel.
pub const ZERO_HASH: Hash = Hash([0u8; HASH_SIZE]);

impl Hash {
    /// All-zero `Hash` sentinel.
    pub const ZERO: Hash = ZERO_HASH;

    /// Returns the FIPS-202 SHA3-256 digest of `data` (`types.NewHash`).
    pub fn new(data: &[u8]) -> Self {
        Self(crypto::hash_bytes(data))
    }

    /// Returns the FIPS-202 SHA3-256 digest of multiple slices concatenated.
    pub fn from_parts(parts: &[&[u8]]) -> Self {
        Self(crypto::hash(parts))
    }

    /// Const-evaluable hex parser for compile-time protocol constants (64 ASCII hex chars).
    pub const fn from_hex_const(s: &str) -> Self {
        let bytes = s.as_bytes();
        assert!(bytes.len() == 2 * HASH_SIZE, "invalid const hex hash size");
        let mut out = [0u8; HASH_SIZE];
        let mut i = 0;
        while i < HASH_SIZE {
            let hi = hex_nibble_const(bytes[2 * i]);
            let lo = hex_nibble_const(bytes[2 * i + 1]);
            out[i] = (hi << 4) | lo;
            i += 1;
        }
        Self(out)
    }

    /// Builds a `Hash` from exactly 32 raw bytes (`types.BytesToHash`).
    pub fn from_bytes(b: &[u8]) -> Result<Self, TypeError> {
        let mut h = Self::ZERO;
        h.set_bytes(b)?;
        Ok(h)
    }

    /// Like [`Hash::from_bytes`] but panics on invalid length (`types.BytesToHashPanic`).
    pub fn from_bytes_panic(b: &[u8]) -> Self {
        Self::from_bytes(b).expect("invalid hash bytes")
    }

    /// Overwrites `self` with `b` if `b.len() == 32`; otherwise leaves `self` unchanged and errors.
    pub fn set_bytes(&mut self, b: &[u8]) -> Result<(), TypeError> {
        if b.len() != HASH_SIZE {
            return Err(TypeError::InvalidHashSize(b.len()));
        }
        self.0.copy_from_slice(b);
        Ok(())
    }

    /// Parses a 64-character hex string (upper or lower case, no `0x` prefix; `types.HexToHash`).
    pub fn from_hex(hex_str: &str) -> Result<Self, TypeError> {
        if hex_str.len() != 2 * HASH_SIZE {
            return Err(TypeError::InvalidHexHashSize(hex_str.len()));
        }
        let decoded = decode_hex_exact::<HASH_SIZE>(hex_str)
            .map_err(|e| TypeError::InvalidHex(e.to_string()))?;
        Ok(Self(decoded))
    }

    /// Like [`Hash::from_hex`] but panics on invalid input (`types.HexToHashPanic`).
    pub fn from_hex_panic(hex_str: &str) -> Self {
        Self::from_hex(hex_str).expect("invalid hex hash")
    }

    /// Returns the raw 32-byte array reference.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; HASH_SIZE] {
        &self.0
    }

    /// Returns the raw 32 bytes as a slice.
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// Reports whether this hash equals [`Hash::ZERO`].
    #[inline]
    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }

    /// Converts to [`HashProto`].
    pub fn to_proto(&self) -> HashProto {
        HashProto {
            hash: self.0.to_vec(),
        }
    }

    /// Decodes from `Option<&HashProto>` (`types.DeProtoHash`).
    pub fn from_proto(pb: Option<&HashProto>) -> Result<Self, TypeError> {
        let Some(pb) = pb else {
            return Err(TypeError::DeProtoNil("hash".to_string()));
        };
        if pb.hash.len() != HASH_SIZE {
            return Err(TypeError::DeProtoWrongSize {
                kind: "hash",
                expected: HASH_SIZE,
                got: pb.hash.len(),
            });
        }
        let mut out = [0u8; HASH_SIZE];
        out.copy_from_slice(&pb.hash);
        Ok(Self(out))
    }
}

const fn hex_nibble_const(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => panic!("invalid hex character in const hash"),
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let buf = encode_hex_stack::<HASH_SIZE, 64>(&self.0);
        let s = std::str::from_utf8(&buf).expect("encode_hex_stack always emits ASCII");
        f.write_str(s)
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Hash {
    type Err = TypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_hex(s)
    }
}

impl AsRef<[u8]> for Hash {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<[u8; HASH_SIZE]> for Hash {
    fn from(bytes: [u8; HASH_SIZE]) -> Self {
        Self(bytes)
    }
}

impl Serialize for Hash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Hash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Match Go `encoding/json`: `null` into a non-pointer `Hash` is a no-op (zero hash),
        // while `Option<Hash>` intercepts `null` as `None` before calling this impl.
        match Option::<String>::deserialize(deserializer)? {
            None => Ok(Self::ZERO),
            Some(s) => Self::from_hex(&s).map_err(serde::de::Error::custom),
        }
    }
}

impl Hash {
    /// Encodes this 32-byte hash as an RLP byte string (`0xa0 || bytes[32]`).
    #[inline]
    pub fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_bytes(&self.0, out);
    }

    /// Returns the exact RLP-encoded byte length (`33`).
    #[inline]
    #[must_use]
    pub const fn rlp_encoded_len(&self) -> usize {
        rlp::bytes_encoded_len(&self.0)
    }

    /// Decodes a 32-byte hash from an RLP byte string.
    #[inline]
    pub fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        Ok(Self(rlp::decode_fixed_bytes::<HASH_SIZE>(buf)?))
    }
}

/// Convenience free function matching Go `types.NewHash`.
#[inline]
pub fn new_hash(data: &[u8]) -> Hash {
    Hash::new(data)
}

/// Convenience free function matching Go `types.DeProtoHash`.
#[inline]
pub fn de_proto_hash(pb: Option<&HashProto>) -> Result<Hash, TypeError> {
    Hash::from_proto(pb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_de_proto_hash_nil_proto() {
        let err = de_proto_hash(None).unwrap_err();
        assert_eq!(err.to_string(), "invalid DeProto - nil hash proto");
    }

    #[test]
    fn test_de_proto_hash_wrong_length() {
        let pb = HashProto {
            hash: vec![1, 2, 3, 4, 5],
        };
        let err = de_proto_hash(Some(&pb)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid DeProto - wanted hash size 32 but got 5"
        );
    }

    #[test]
    fn test_de_proto_hash_valid() {
        let mut raw = [0u8; 32];
        raw[0] = 1;
        raw[1] = 2;
        raw[2] = 3;
        let h = Hash(raw);
        let pb = h.to_proto();
        let got = de_proto_hash(Some(&pb)).unwrap();
        assert_eq!(got, h);
    }

    #[test]
    fn test_hash_rlp_roundtrip() {
        let h = Hash::new(b"zenon");
        let mut encoded = Vec::new();
        h.rlp_encode(&mut encoded);
        assert_eq!(encoded.len(), 33); // 0xa0 (0x80 + 32) + 32 bytes
        assert_eq!(encoded.len(), h.rlp_encoded_len());
        rlp::validate_rlp_frame(&encoded).unwrap();
        let mut slice = encoded.as_slice();
        let decoded = Hash::rlp_decode(&mut slice).unwrap();
        assert!(slice.is_empty());
        assert_eq!(decoded, h);
    }
}
