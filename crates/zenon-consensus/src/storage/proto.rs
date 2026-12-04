//! Iterative, zero-`prost` Protobuf wire schemas for `consensus/storage`
//! (`point.proto` and `election_data.proto`).
//!
//! Field tags and wire types match `go-zenon/dev` byte-for-byte (`PORTING.md` §2.1 &
//! `docs/ARCHITECTURE_UPGRADE_PLAN.md` §8.1):
//! - `ProducerDetailProto.{factual_num, expected_num}` use `fixed32` (`WireType::Fixed32` = 5).
//! - Unknown tags and known tags arriving with a mismatched wire type are skipped iteratively via
//!   [`zenon_common::protowire::skip_field_iterative`] (zero thread-stack recursion, matching
//!   `google.golang.org/protobuf`).

use zenon_common::protowire::{
    decode_bytes, decode_fixed32, decode_string, decode_tag, encode_bytes_field,
    encode_bytes_field_always, encode_fixed32_field, encode_message_field, encode_string_field,
    skip_field_iterative, ProtoError, WireType,
};

/// Mirrors `storage.ProducerDetailProto` from `consensus/storage/point.proto`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProducerDetailProto {
    /// Tag 1: `string name`
    pub name: String,
    /// Tag 2: `fixed32 factualNum` (wire type 5, 4-byte LE)
    pub factual_num: u32,
    /// Tag 3: `fixed32 expectedNum` (wire type 5, 4-byte LE)
    pub expected_num: u32,
    /// Tag 4: `bytes weight` (minimal unsigned big-endian, empty for 0)
    pub weight: Vec<u8>,
}

impl ProducerDetailProto {
    /// Appends the Protobuf v3 wire encoding of `self` to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_string_field(1, &self.name, out);
        encode_fixed32_field(2, self.factual_num, out);
        encode_fixed32_field(3, self.expected_num, out);
        encode_bytes_field(4, &self.weight, out);
    }

    /// Encodes `self` into a newly allocated Protobuf wire buffer.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.name.len() + self.weight.len() + 16);
        self.encode_into(&mut out);
        out
    }

    /// Decodes wire bytes with Go `google.golang.org/protobuf` semantics, skipping unknown tags
    /// and known tags with mismatched wire types iteratively.
    pub fn decode_go(mut buf: &[u8]) -> Result<Self, ProtoError> {
        let mut detail = Self::default();
        while !buf.is_empty() {
            let (tag, wire_type) = decode_tag(&mut buf)?;
            match (tag, wire_type) {
                (1, WireType::Bytes) => {
                    detail.name = decode_string(&mut buf)?.to_owned();
                }
                (2, WireType::Fixed32) => {
                    detail.factual_num = decode_fixed32(&mut buf)?;
                }
                (3, WireType::Fixed32) => {
                    detail.expected_num = decode_fixed32(&mut buf)?;
                }
                (4, WireType::Bytes) => {
                    detail.weight = decode_bytes(&mut buf)?.to_vec();
                }
                _ => {
                    skip_field_iterative(wire_type, tag, &mut buf)?;
                }
            }
        }
        Ok(detail)
    }
}

/// Mirrors `storage.ConsensusPointProto` from `consensus/storage/point.proto`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConsensusPointProto {
    /// Tag 1: `bytes prevHash`
    pub prev_hash: Vec<u8>,
    /// Tag 2: `bytes endHash`
    pub end_hash: Vec<u8>,
    /// Tag 3: `bytes totalWeight` (minimal unsigned big-endian, empty for 0)
    pub total_weight: Vec<u8>,
    /// Tag 4: `repeated ProducerDetailProto content`
    pub content: Vec<ProducerDetailProto>,
}

impl ConsensusPointProto {
    /// Appends the Protobuf v3 wire encoding of `self` to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_bytes_field(1, &self.prev_hash, out);
        encode_bytes_field(2, &self.end_hash, out);
        encode_bytes_field(3, &self.total_weight, out);
        if !self.content.is_empty() {
            let mut scratch = Vec::with_capacity(64);
            for item in &self.content {
                scratch.clear();
                item.encode_into(&mut scratch);
                encode_message_field(4, &scratch, out);
            }
        }
    }

    /// Encodes `self` into a newly allocated Protobuf wire buffer.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            self.prev_hash.len()
                + self.end_hash.len()
                + self.total_weight.len()
                + self.content.len() * 40
                + 16,
        );
        self.encode_into(&mut out);
        out
    }

    /// Decodes wire bytes with Go `google.golang.org/protobuf` semantics, skipping unknown tags
    /// and known tags with mismatched wire types iteratively.
    pub fn decode_go(mut buf: &[u8]) -> Result<Self, ProtoError> {
        let mut pb = Self::default();
        while !buf.is_empty() {
            let (tag, wire_type) = decode_tag(&mut buf)?;
            match (tag, wire_type) {
                (1, WireType::Bytes) => {
                    pb.prev_hash = decode_bytes(&mut buf)?.to_vec();
                }
                (2, WireType::Bytes) => {
                    pb.end_hash = decode_bytes(&mut buf)?.to_vec();
                }
                (3, WireType::Bytes) => {
                    pb.total_weight = decode_bytes(&mut buf)?.to_vec();
                }
                (4, WireType::Bytes) => {
                    let sub = decode_bytes(&mut buf)?;
                    pb.content.push(ProducerDetailProto::decode_go(sub)?);
                }
                _ => {
                    skip_field_iterative(wire_type, tag, &mut buf)?;
                }
            }
        }
        Ok(pb)
    }
}

/// Mirrors `storage.PillarDelegationProto` from `consensus/storage/election_data.proto`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PillarDelegationProto {
    /// Tag 1: `bytes producingAddress`
    pub producing_address: Vec<u8>,
    /// Tag 2: `string name`
    pub name: String,
    /// Tag 3: `bytes weight` (minimal unsigned big-endian, empty for 0)
    pub weight: Vec<u8>,
}

impl PillarDelegationProto {
    /// Appends the Protobuf v3 wire encoding of `self` to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        encode_bytes_field(1, &self.producing_address, out);
        encode_string_field(2, &self.name, out);
        encode_bytes_field(3, &self.weight, out);
    }

    /// Encodes `self` into a newly allocated Protobuf wire buffer.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            self.producing_address.len() + self.name.len() + self.weight.len() + 12,
        );
        self.encode_into(&mut out);
        out
    }

    /// Decodes wire bytes with Go `google.golang.org/protobuf` semantics, skipping unknown tags
    /// and known tags with mismatched wire types iteratively.
    pub fn decode_go(mut buf: &[u8]) -> Result<Self, ProtoError> {
        let mut del = Self::default();
        while !buf.is_empty() {
            let (tag, wire_type) = decode_tag(&mut buf)?;
            match (tag, wire_type) {
                (1, WireType::Bytes) => {
                    del.producing_address = decode_bytes(&mut buf)?.to_vec();
                }
                (2, WireType::Bytes) => {
                    del.name = decode_string(&mut buf)?.to_owned();
                }
                (3, WireType::Bytes) => {
                    del.weight = decode_bytes(&mut buf)?.to_vec();
                }
                _ => {
                    skip_field_iterative(wire_type, tag, &mut buf)?;
                }
            }
        }
        Ok(del)
    }
}

/// Mirrors `storage.ElectionDataProto` from `consensus/storage/election_data.proto`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElectionDataProto {
    /// Tag 1: `repeated bytes producers`
    pub producers: Vec<Vec<u8>>,
    /// Tag 2: `repeated PillarDelegationProto delegations`
    pub delegations: Vec<PillarDelegationProto>,
}

impl ElectionDataProto {
    /// Appends the Protobuf v3 wire encoding of `self` to `out`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        // Repeated `bytes` elements are always emitted (even if an entry is empty).
        for producer in &self.producers {
            encode_bytes_field_always(1, producer, out);
        }
        if !self.delegations.is_empty() {
            let mut scratch = Vec::with_capacity(64);
            for del in &self.delegations {
                scratch.clear();
                del.encode_into(&mut scratch);
                encode_message_field(2, &scratch, out);
            }
        }
    }

    /// Encodes `self` into a newly allocated Protobuf wire buffer.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.producers.len() * 22 + self.delegations.len() * 48);
        self.encode_into(&mut out);
        out
    }

    /// Decodes wire bytes with Go `google.golang.org/protobuf` semantics, skipping unknown tags
    /// and known tags with mismatched wire types iteratively.
    pub fn decode_go(mut buf: &[u8]) -> Result<Self, ProtoError> {
        let mut pb = Self::default();
        while !buf.is_empty() {
            let (tag, wire_type) = decode_tag(&mut buf)?;
            match (tag, wire_type) {
                (1, WireType::Bytes) => {
                    pb.producers.push(decode_bytes(&mut buf)?.to_vec());
                }
                (2, WireType::Bytes) => {
                    let sub = decode_bytes(&mut buf)?;
                    pb.delegations.push(PillarDelegationProto::decode_go(sub)?);
                }
                _ => {
                    skip_field_iterative(wire_type, tag, &mut buf)?;
                }
            }
        }
        Ok(pb)
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::protowire::{encode_tag, MAX_GROUP_DEPTH};
    use zenon_testkit::{check_prop, prop_assert_eq};

    use super::*;

    #[test]
    fn producer_detail_uses_fixed32_wire_type_5() {
        let detail = ProducerDetailProto {
            name: "p".into(),
            factual_num: 9,
            expected_num: 10,
            weight: vec![0x2a],
        };
        let encoded = detail.encode_to_vec();
        // tag 1 (0x0a) len 1 'p', tag 2 fixed32 (0x15) 9 LE, tag 3 fixed32 (0x1d) 10 LE, tag 4 (0x22) len 1 0x2a
        assert_eq!(
            encoded,
            vec![
                0x0a, 0x01, b'p', 0x15, 0x09, 0x00, 0x00, 0x00, 0x1d, 0x0a, 0x00, 0x00, 0x00, 0x22,
                0x01, 0x2a,
            ]
        );
        assert_eq!(ProducerDetailProto::decode_go(&encoded), Ok(detail));
    }

    #[test]
    fn repeated_empty_entries_and_deep_group_skip() {
        let ed = ElectionDataProto {
            producers: vec![Vec::new(), vec![1, 2]],
            delegations: vec![PillarDelegationProto::default()],
        };
        let bytes = ed.encode_to_vec();
        assert_eq!(ElectionDataProto::decode_go(&bytes), Ok(ed));

        // Deep nested unknown group at Go's exact max accepted depth (`MAX_GROUP_DEPTH + 1`)
        // skips iteratively without blowing the stack, and depth + 2 fails cleanly.
        let mut ok_group = Vec::with_capacity((MAX_GROUP_DEPTH + 1) * 2);
        for _ in 0..=MAX_GROUP_DEPTH {
            encode_tag(99, WireType::StartGroup, &mut ok_group);
        }
        for _ in 0..=MAX_GROUP_DEPTH {
            encode_tag(99, WireType::EndGroup, &mut ok_group);
        }
        assert_eq!(
            ConsensusPointProto::decode_go(&ok_group),
            Ok(ConsensusPointProto::default())
        );

        let mut too_deep = Vec::with_capacity((MAX_GROUP_DEPTH + 2) * 2);
        for _ in 0..=(MAX_GROUP_DEPTH + 1) {
            encode_tag(99, WireType::StartGroup, &mut too_deep);
        }
        for _ in 0..=(MAX_GROUP_DEPTH + 1) {
            encode_tag(99, WireType::EndGroup, &mut too_deep);
        }
        assert_eq!(
            ConsensusPointProto::decode_go(&too_deep),
            Err(ProtoError::GroupDepthExceeded)
        );
    }

    #[test]
    fn prop_consensus_proto_roundtrip() {
        check_prop("consensus_proto_roundtrip", |g| {
            let content_len = g.range_usize(0..=5);
            let mut content = Vec::with_capacity(content_len);
            for i in 0..content_len {
                content.push(ProducerDetailProto {
                    name: format!("p{i}_{}", g.u8()),
                    factual_num: g.boundary_u32(),
                    expected_num: g.boundary_u32(),
                    weight: g.bytes(0..=32),
                });
            }
            let pt = ConsensusPointProto {
                prev_hash: g.bytes(0..=32),
                end_hash: g.bytes(0..=32),
                total_weight: g.bytes(0..=32),
                content,
            };
            let pt_bytes = pt.encode_to_vec();
            prop_assert_eq!(ConsensusPointProto::decode_go(&pt_bytes), Ok(pt));

            let p_len = g.range_usize(0..=5);
            let producers = (0..p_len).map(|_| g.bytes(0..=20)).collect();
            let d_len = g.range_usize(0..=5);
            let delegations = (0..d_len)
                .map(|i| PillarDelegationProto {
                    producing_address: g.bytes(0..=20),
                    name: format!("d{i}_{}", g.u8()),
                    weight: g.bytes(0..=32),
                })
                .collect();
            let ed = ElectionDataProto {
                producers,
                delegations,
            };
            let ed_bytes = ed.encode_to_vec();
            prop_assert_eq!(ElectionDataProto::decode_go(&ed_bytes), Ok(ed));
            Ok(())
        });
    }
}
