//! Global account block identifier (`Address` + `HashHeight`) with 60-byte raw, Protobuf,
//! flattened JSON, and nested-list RLP codecs.
//!
//! 1:1 port of Go `common/types/account_header.go`.

use std::fmt;

use alloy_rlp::{BufMut, Decodable, Encodable, Header};
use prost::Message;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::address::{Address, ADDRESS_SIZE};
use super::hash::Hash;
use super::hash_height::HashHeight;
use super::proto::AccountHeaderProto;
use super::TypeError;

/// Identifies an account block globally: owning [`Address`] plus chain-local [`HashHeight`].
///
/// - **JSON**: Flattened (`{"address":"z1...","hash":"...","height":...}`), matching Go's embedded `HashHeight`.
///   Deserialization matches Go `encoding/json` (case-insensitive field names, missing fields default to zero,
///   `null` is a no-op, unknown fields ignored).
/// - **Raw bytes (60B)**: `address[20] || be_u64(height) || hash[32]` (**height precedes hash**, opposite of `HashHeight::bytes()`!).
/// - **Ordering (`Ord`)**: Lexicographical by `(address, height, hash)`, matching `AccountHeader::bytes()` (used by `NewMomentumContent` sorting).
/// - **RLP (`PORTING.md` §2.1b)**: Nested 2-element list `[Address[20], [Hash[32], Height]]` (NOT flat 3-element!).
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug, Serialize)]
pub struct AccountHeader {
    pub address: Address,
    #[serde(flatten)]
    pub hash_height: HashHeight,
}

impl<'de> Deserialize<'de> for AccountHeader {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AccountHeaderVisitor;

        impl<'de> Visitor<'de> for AccountHeaderVisitor {
            type Value = AccountHeader;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an AccountHeader JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(AccountHeader::default())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(AccountHeader::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut address = Address::ZERO;
                let mut hash = Hash::ZERO;
                let mut height = 0u64;
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("address") {
                        if let Some(a) = map.next_value::<Option<Address>>()? {
                            address = a;
                        }
                    } else if key.eq_ignore_ascii_case("hash") {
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
                Ok(AccountHeader {
                    address,
                    hash_height: HashHeight { hash, height },
                })
            }
        }

        deserializer.deserialize_any(AccountHeaderVisitor)
    }
}

impl Ord for AccountHeader {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.address
            .cmp(&other.address)
            .then_with(|| self.hash_height.height.cmp(&other.hash_height.height))
            .then_with(|| self.hash_height.hash.cmp(&other.hash_height.hash))
    }
}

impl PartialOrd for AccountHeader {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl AccountHeader {
    /// Creates a new `AccountHeader`.
    pub const fn new(address: Address, hash_height: HashHeight) -> Self {
        Self {
            address,
            hash_height,
        }
    }

    /// Returns the chain-local [`HashHeight`] identifier.
    #[inline]
    pub const fn identifier(&self) -> HashHeight {
        self.hash_height
    }

    /// Returns the fixed 60-byte encoding: `address[20] || be_u64(height) || hash[32]`.
    pub fn bytes(&self) -> [u8; 60] {
        let mut out = [0u8; 60];
        out[..ADDRESS_SIZE].copy_from_slice(self.address.as_bytes());
        out[ADDRESS_SIZE..ADDRESS_SIZE + 8].copy_from_slice(&self.hash_height.height.to_be_bytes());
        out[ADDRESS_SIZE + 8..].copy_from_slice(self.hash_height.hash.as_bytes());
        out
    }

    /// Converts to [`AccountHeaderProto`].
    pub fn to_proto(&self) -> AccountHeaderProto {
        AccountHeaderProto {
            address: Some(self.address.to_proto()),
            hash_height: Some(self.hash_height.to_proto()),
        }
    }

    /// Decodes from `Option<&AccountHeaderProto>` (`types.DeProtoAccountHeader`).
    ///
    /// Preserves Go's exact check order and error wrapping:
    /// 1. `None` -> `"invalid DeProto - nil account header proto"`
    /// 2. `HashHeight::from_proto` (unwrapped)
    /// 3. `Address::from_proto` (wrapped with `"invalid address: ..."`)
    pub fn from_proto(pb: Option<&AccountHeaderProto>) -> Result<Self, TypeError> {
        let Some(pb) = pb else {
            return Err(TypeError::DeProtoNil("account header".to_string()));
        };
        let hash_height = HashHeight::from_proto(pb.hash_height.as_ref())?;
        let address = Address::from_proto(pb.address.as_ref())
            .map_err(|e| TypeError::InvalidAccountHeaderAddress(Box::new(e)))?;
        Ok(Self {
            address,
            hash_height,
        })
    }

    /// Encodes as Protobuf wire bytes (`AccountHeader.Serialize`).
    pub fn serialize(&self) -> Vec<u8> {
        self.to_proto().encode_to_vec()
    }

    /// Decodes from Protobuf wire bytes (`types.DeserializeAccountHeader`).
    pub fn deserialize(data: &[u8]) -> Result<Self, TypeError> {
        let pb =
            AccountHeaderProto::decode(data).map_err(|e| TypeError::Protobuf(e.to_string()))?;
        Self::from_proto(Some(&pb))
    }
}

/// Explicit nested-list RLP encoding matching Go's embedded `HashHeight` reflection layout:
/// `[Address[20], [Hash[32], Height]]`.
impl Encodable for AccountHeader {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len = self.address.length() + self.hash_height.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.address.encode(out);
        self.hash_height.encode(out);
    }

    fn length(&self) -> usize {
        let payload_len = self.address.length() + self.hash_height.length();
        Header {
            list: true,
            payload_length: payload_len,
        }
        .length()
            + payload_len
    }
}

impl Decodable for AccountHeader {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let header = Header::decode(buf)?;
        if !header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let mut payload = buf
            .get(..header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        *buf = &buf[header.payload_length..];
        let address = Address::decode(&mut payload)?;
        let hash_height = HashHeight::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::ListLengthMismatch {
                expected: header.payload_length - payload.len(),
                got: header.payload_length,
            });
        }
        Ok(Self {
            address,
            hash_height,
        })
    }
}

/// Convenience free function matching Go `types.DeProtoAccountHeader`.
#[inline]
pub fn de_proto_account_header(
    pb: Option<&AccountHeaderProto>,
) -> Result<AccountHeader, TypeError> {
    AccountHeader::from_proto(pb)
}

/// Convenience free function matching Go `types.DeserializeAccountHeader`.
#[inline]
pub fn deserialize_account_header(data: &[u8]) -> Result<AccountHeader, TypeError> {
    AccountHeader::deserialize(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::hash::Hash;
    use crate::types::proto::{AddressProto, HashProto};

    #[test]
    fn test_de_proto_account_header_malformed_address() {
        let mut a = [0u8; 20];
        a[..3].copy_from_slice(&[1, 2, 3]);
        let mut h = [0u8; 32];
        h[..3].copy_from_slice(&[4, 5, 6]);
        let valid = AccountHeader::new(Address(a), HashHeight::new(Hash(h), 42));
        let mut pb = valid.to_proto();
        pb.address = Some(AddressProto {
            address: vec![1, 2, 3, 4, 5],
        });
        let err = de_proto_account_header(Some(&pb)).unwrap_err();
        assert!(err.to_string().contains("invalid address"), "got: {err}");
    }

    #[test]
    fn test_deserialize_account_header_malformed_hash() {
        let mut a = [0u8; 20];
        a[..3].copy_from_slice(&[1, 2, 3]);
        let mut h = [0u8; 32];
        h[..3].copy_from_slice(&[4, 5, 6]);
        let valid = AccountHeader::new(Address(a), HashHeight::new(Hash(h), 42));
        let mut pb = valid.to_proto();
        pb.hash_height.as_mut().unwrap().hash = Some(HashProto {
            hash: vec![1, 2, 3, 4, 5],
        });
        let data = pb.encode_to_vec();
        let err = deserialize_account_header(&data).unwrap_err();
        assert!(
            err.to_string().contains("wanted hash size 32 but got 5"),
            "got: {err}"
        );
    }

    #[test]
    fn test_account_header_rlp_is_nested_two_element_list() {
        let ah = AccountHeader::new(
            crate::types::address::PLASMA_CONTRACT,
            HashHeight::new(Hash::new(b"block"), 7),
        );
        let encoded = alloy_rlp::encode(ah);

        // Manually verify outer list has 2 elements: Address[20], then nested list [Hash[32], 7]
        let mut slice = encoded.as_slice();
        let outer = Header::decode(&mut slice).unwrap();
        assert!(outer.list);
        assert_eq!(outer.payload_length, slice.len());
        let addr = Address::decode(&mut slice).unwrap();
        assert_eq!(addr, ah.address);
        let inner = Header::decode(&mut slice).unwrap();
        assert!(inner.list);
        assert_eq!(inner.payload_length, slice.len());
        let hash = Hash::decode(&mut slice).unwrap();
        let height = <u64 as Decodable>::decode(&mut slice).unwrap();
        assert_eq!(hash, ah.hash_height.hash);
        assert_eq!(height, 7);
        assert!(slice.is_empty());

        let decoded: AccountHeader = alloy_rlp::decode_exact(&encoded).unwrap();
        assert_eq!(decoded, ah);
    }

    #[test]
    fn test_account_header_ord_matches_bytes() {
        let addr_a = Address([0x00; 20]);
        let addr_b = Address([0x01; 20]);
        let high_hash = Hash([0xff; 32]);
        let low_hash = Hash([0x01; 32]);

        // Same address: lower height with HIGHER hash MUST sort before higher height with LOWER hash.
        let h1 = AccountHeader::new(addr_a, HashHeight::new(high_hash, 1));
        let h2 = AccountHeader::new(addr_a, HashHeight::new(low_hash, 2));
        let h3 = AccountHeader::new(addr_a, HashHeight::new(high_hash, 2));
        let h4 = AccountHeader::new(addr_b, HashHeight::new(low_hash, 1));

        let mut list = [h4, h3, h2, h1];
        list.sort();
        assert_eq!(list, [h1, h2, h3, h4]);

        for pair in list.windows(2) {
            assert_eq!(
                pair[0].cmp(&pair[1]),
                pair[0].bytes().cmp(&pair[1].bytes()),
                "Ord must agree with AccountHeader::bytes()"
            );
            assert!(pair[0].bytes() < pair[1].bytes());
        }
    }

    #[test]
    fn test_account_header_json_case_insensitive_and_null_noop() {
        let addr = crate::types::address::PLASMA_CONTRACT;
        let h = Hash::new(b"ah-json");

        // Top-level null -> default zero (Option<AccountHeader> still returns None).
        assert_eq!(
            serde_json::from_str::<AccountHeader>("null").unwrap(),
            AccountHeader::default()
        );
        assert_eq!(
            serde_json::from_str::<Option<AccountHeader>>("null").unwrap(),
            None
        );

        // Case-insensitive keys + unknown extra key ignored.
        let mixed = format!(r#"{{"ADDRESS":"{addr}","HaSh":"{h}","Height":99,"ignored":true}}"#);
        let parsed: AccountHeader = serde_json::from_str(&mixed).unwrap();
        assert_eq!(parsed, AccountHeader::new(addr, HashHeight::new(h, 99)));

        // Missing or null fields default to zero without failing.
        let partial = r#"{"address":null,"hash":null,"height":null}"#;
        assert_eq!(
            serde_json::from_str::<AccountHeader>(partial).unwrap(),
            AccountHeader::default()
        );
        assert_eq!(
            serde_json::from_str::<AccountHeader>("{}").unwrap(),
            AccountHeader::default()
        );
    }
}
