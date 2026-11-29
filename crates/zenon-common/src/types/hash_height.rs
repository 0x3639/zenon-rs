//! Canonical `(Hash, Height)` block identifier with 40-byte raw, Protobuf, JSON, and RLP codecs.
//!
//! 1:1 port of Go `common/types/hash_height.go`.

use std::fmt;

use alloy_rlp::{BufMut, Decodable, Encodable, Header};
use prost::Message;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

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
        let Some(pb) = pb else {
            return Err(TypeError::DeProtoNil("hash height".to_string()));
        };
        let hash = Hash::from_proto(pb.hash.as_ref())?;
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

impl Encodable for HashHeight {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len = self.hash.length() + self.height.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.hash.encode(out);
        Encodable::encode(&self.height, out);
    }

    fn length(&self) -> usize {
        let payload_len = self.hash.length() + self.height.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for HashHeight {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let header = Header::decode(buf)?;
        if !header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let mut payload = buf
            .get(..header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        *buf = &buf[header.payload_length..];
        let hash = Hash::decode(&mut payload)?;
        let height = <u64 as Decodable>::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::ListLengthMismatch {
                expected: header.payload_length - payload.len(),
                got: header.payload_length,
            });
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
        assert_eq!(err.to_string(), "invalid DeProto - nil hash proto");
    }

    #[test]
    fn test_hash_height_rlp_roundtrip() {
        let hh = HashHeight::new(Hash::new(b"momentum"), 42);
        let encoded = alloy_rlp::encode(hh);
        let decoded: HashHeight = alloy_rlp::decode_exact(&encoded).unwrap();
        assert_eq!(decoded, hh);
    }
}
