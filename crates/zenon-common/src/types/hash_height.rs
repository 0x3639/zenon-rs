//! Canonical `(Hash, Height)` block identifier with 40-byte raw, Protobuf, JSON, and RLP codecs.
//!
//! 1:1 port of Go `common/types/hash_height.go`.

use std::fmt;

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::rlp::{self, RlpError};

use super::hash::{Hash, HASH_SIZE};
use super::proto::HashHeightProto;
use super::TypeError;

/// Pairs a block's 32-byte [`Hash`] with its `u64` chain height.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize)]
pub struct HashHeight {
    pub hash: Hash,
    pub height: u64,
}

impl<'de> Deserialize<'de> for HashHeight {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HashHeightVisitor;

        impl<'de> Visitor<'de> for HashHeightVisitor {
            type Value = HashHeight;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a HashHeight JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(HashHeight::ZERO)
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(HashHeight::ZERO)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut hash = Hash::ZERO;
                let mut height = 0u64;
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("hash") {
                        if let Some(h) = map.next_value::<Option<Hash>>()? {
                            hash = h;
                        }
                    } else if key.eq_ignore_ascii_case("height") {
                        if let Some(h) = map.next_value::<Option<u64>>()? {
                            height = h;
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(HashHeight { hash, height })
            }
        }

        deserializer.deserialize_any(HashHeightVisitor)
    }
}

/// Zero `HashHeight` sentinel (zero hash, height 0).
pub const ZERO_HASH_HEIGHT: HashHeight = HashHeight {
    hash: Hash::ZERO,
    height: 0,
};

impl HashHeight {
    /// Zero `HashHeight` sentinel.
    pub const ZERO: Self = ZERO_HASH_HEIGHT;

    /// Creates a new `HashHeight`.
    pub const fn new(hash: Hash, height: u64) -> Self {
        Self { hash, height }
    }

    /// Reports whether this identifier equals [`HashHeight::ZERO`].
    #[inline]
    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }

    /// Returns the fixed 40-byte encoding: `hash[32] || be_u64(height)`.
    pub fn bytes(&self) -> [u8; 40] {
        let mut out = [0u8; 40];
        out[..HASH_SIZE].copy_from_slice(self.hash.as_bytes());
        out[HASH_SIZE..].copy_from_slice(&self.height.to_be_bytes());
        out
    }

    /// Converts to [`HashHeightProto`].
    pub fn to_proto(&self) -> HashHeightProto {
        HashHeightProto {
            hash: Some(self.hash.to_proto()),
            height: self.height,
        }
    }

    /// Decodes from `Option<&HashHeightProto>` (`types.DeProtoHashHeight`).
    pub fn from_proto(pb: Option<&HashHeightProto>) -> Result<Self, TypeError> {
        const INVALID: TypeError = TypeError::InvalidProto("HashHeightProto");
        let pb = pb.ok_or(INVALID)?;
        let hash = Hash::from_proto(pb.hash.as_ref()).map_err(|_| INVALID)?;
        Ok(Self {
            hash,
            height: pb.height,
        })
    }

    /// Encodes as Protobuf wire bytes (`HashHeight.Serialize`).
    pub fn serialize(&self) -> Vec<u8> {
        self.to_proto().encode_to_vec()
    }

    /// Decodes from Protobuf wire bytes (`types.DeserializeHashHeight`).
    pub fn deserialize(data: &[u8]) -> Result<Self, TypeError> {
        let pb = HashHeightProto::decode(data).map_err(|e| TypeError::Protobuf(e.to_string()))?;
        Self::from_proto(Some(&pb))
    }
}

#[inline]
const fn u64_rlp_len(v: u64) -> usize {
    if v < 0x80 {
        1
    } else {
        1 + ((u64::BITS - v.leading_zeros()).div_ceil(8) as usize)
    }
}

impl HashHeight {
    /// Encodes `[Hash[32], Height]` as a canonical RLP list.
    pub fn rlp_encode(&self, out: &mut Vec<u8>) {
        let payload_len = self.hash.rlp_encoded_len() + u64_rlp_len(self.height);
        rlp::encode_list_header(payload_len, out);
        self.hash.rlp_encode(out);
        rlp::encode_u64(self.height, out);
    }

    /// Returns the exact RLP-encoded byte length.
    #[must_use]
    pub const fn rlp_encoded_len(&self) -> usize {
        let payload_len = self.hash.rlp_encoded_len() + u64_rlp_len(self.height);
        rlp::list_header_len(payload_len) + payload_len
    }

    /// Decodes `[Hash[32], Height]` from a canonical RLP list.
    pub fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let hash = Hash::rlp_decode(&mut payload)?;
        let height = rlp::decode_u64(&mut payload)?;
        if !payload.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(Self { hash, height })
    }
}

/// Convenience free function matching Go `types.DeProtoHashHeight`.
#[inline]
pub fn de_proto_hash_height(pb: Option<&HashHeightProto>) -> Result<HashHeight, TypeError> {
    HashHeight::from_proto(pb)
}

/// Convenience free function matching Go `types.DeserializeHashHeight`.
#[inline]
pub fn deserialize_hash_height(data: &[u8]) -> Result<HashHeight, TypeError> {
    HashHeight::deserialize(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_deserialize_hash_height_malformed_nil_hash() {
        let pb = HashHeightProto {
            hash: None,
            height: 42,
        };
        let data = pb.encode_to_vec();
        let err = deserialize_hash_height(&data).unwrap_err();
        assert_eq!(err.to_string(), "nom: invalid HashHeightProto");
    }

    #[test]
    fn test_hash_height_rlp_roundtrip() {
        let hh = HashHeight::new(Hash::new(b"momentum"), 42);
        let mut encoded = Vec::new();
        hh.rlp_encode(&mut encoded);
        assert_eq!(encoded.len(), hh.rlp_encoded_len());
        rlp::validate_rlp_frame(&encoded).unwrap();
        let mut slice = encoded.as_slice();
        let decoded = HashHeight::rlp_decode(&mut slice).unwrap();
        assert!(slice.is_empty());
        assert_eq!(decoded, hh);
    }
}
