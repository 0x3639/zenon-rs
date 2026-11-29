//! Consensus `Point` and `ProducerDetail` (`consensus/storage/point.go`).
//!
//! Preserves Go wire semantics:
//! - Minimal big-endian `big.Int.Bytes()` for `totalWeight` and per-pillar `weight` (empty for `0`).
//! - Canonical name-sorted `content` emission on `marshal` (`PORTING.md` §2.1, L5).
//! - Absent/empty `endHash` or `prevHash` on `unmarshal_into` leaves the receiver's existing hash
//!   untouched (decoding into a fresh `Point::default()` yields `Hash::ZERO` without error).
//! - Non-empty `endHash` or `prevHash` with length != 32 fails with `"error hash size N"`.

use std::collections::HashMap;

use num_bigint::{BigInt, Sign};
use prost::Message;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use zenon_common::types::Hash;

use crate::api::serialize_bigint_json_number;
use crate::error::{ConsensusError, PointMergeMismatchDetails};

use super::proto::{ConsensusPointProto, ProducerDetailProto};

/// Encodes a [`BigInt`] as minimal unsigned big-endian bytes matching Go `(*big.Int).Bytes()`
/// (empty `Vec` for `0`, never 32-byte padded).
pub(crate) fn bigint_to_minimal_be_bytes(v: &BigInt) -> Vec<u8> {
    let (sign, bytes) = v.to_bytes_be();
    if sign == Sign::NoSign {
        Vec::new()
    } else {
        bytes
    }
}

/// Decodes minimal unsigned big-endian bytes matching Go `big.NewInt(0).SetBytes(b)`
/// (empty slice -> `BigInt::ZERO`).
pub(crate) fn minimal_be_bytes_to_bigint(bytes: &[u8]) -> BigInt {
    BigInt::from_bytes_be(Sign::Plus, bytes)
}

/// One pillar's statistics within a [`Point`] (`storage.ProducerDetail`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ProducerDetail {
    pub expected_num: u32,
    pub factual_num: u32,
    pub weight: BigInt,
}

impl ProducerDetail {
    /// Creates a new `ProducerDetail`.
    pub fn new(expected_num: u32, factual_num: u32, weight: BigInt) -> Self {
        Self {
            expected_num,
            factual_num,
            weight,
        }
    }

    /// Returns a deep copy (`ProducerDetail.Copy`).
    pub fn copy_detail(&self) -> Self {
        self.clone()
    }

    /// Adds `other`'s production counts and weight into `self` (`ProducerDetail.Merge`).
    pub fn merge(&mut self, other: &ProducerDetail) {
        self.expected_num = self.expected_num.wrapping_add(other.expected_num);
        self.factual_num = self.factual_num.wrapping_add(other.factual_num);
        self.weight += &other.weight;
    }

    /// Adds expected and factual counts to `self`, leaving `weight` untouched
    /// (`ProducerDetail.AddNum`).
    pub fn add_num(&mut self, expected_num: u32, factual_num: u32) {
        self.expected_num = self.expected_num.wrapping_add(expected_num);
        self.factual_num = self.factual_num.wrapping_add(factual_num);
    }
}

impl Serialize for ProducerDetail {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct RawBigInt<'a>(&'a BigInt);
        impl Serialize for RawBigInt<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serialize_bigint_json_number(self.0, serializer)
            }
        }

        let mut s = serializer.serialize_struct("ProducerDetail", 3)?;
        s.serialize_field("ExpectedNum", &self.expected_num)?;
        s.serialize_field("FactualNum", &self.factual_num)?;
        s.serialize_field("Weight", &RawBigInt(&self.weight))?;
        s.end()
    }
}

/// Aggregates pillar statistics over a contiguous range of momentums `(prev_hash, end_hash]`
/// (`storage.Point`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Point {
    /// Last hash that is NOT in this point.
    pub prev_hash: Hash,
    /// Last hash that IS in this point.
    pub end_hash: Hash,
    pub pillars: HashMap<String, ProducerDetail>,
    pub total_weight: BigInt,
}

impl Point {
    /// Returns a point with no pillar details whose range starts and ends at `proof_hash`
    /// (`storage.NewEmptyPoint`).
    pub fn new_empty(proof_hash: Hash) -> Self {
        Self {
            prev_hash: proof_hash,
            end_hash: proof_hash,
            pillars: HashMap::new(),
            total_weight: BigInt::ZERO,
        }
    }

    /// Reports whether the point covers no momentums (`end_hash == prev_hash`; `Point.IsEmpty`).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.end_hash == self.prev_hash
    }

    /// Returns the point formatted as compact JSON for logs and debugging (`Point.Json`).
    pub fn json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Encodes the point as a deterministic `ConsensusPointProto` wire payload (`Point.Marshal`).
    ///
    /// Pillar entries in `content` are emitted sorted ascending by `name` (deterministic canonical
    /// ordering per `PORTING.md` §2.1). Weights use minimal unsigned big-endian bytes (empty for 0).
    pub fn marshal(&self) -> Vec<u8> {
        let mut content = Vec::with_capacity(self.pillars.len());
        if !self.pillars.is_empty() {
            let mut names: Vec<&String> = self.pillars.keys().collect();
            names.sort();
            for name in names {
                let v = &self.pillars[name];
                content.push(ProducerDetailProto {
                    name: name.clone(),
                    factual_num: v.factual_num,
                    expected_num: v.expected_num,
                    weight: bigint_to_minimal_be_bytes(&v.weight),
                });
            }
        }

        let pb = ConsensusPointProto {
            prev_hash: self.prev_hash.bytes().to_vec(),
            end_hash: self.end_hash.bytes().to_vec(),
            total_weight: bigint_to_minimal_be_bytes(&self.total_weight),
            content,
        };
        pb.encode_to_vec()
    }

    /// Decodes a `ConsensusPointProto` wire payload into `self` (`Point.Unmarshal`).
    ///
    /// Matches Go `point.go:98-123` exactly:
    /// - `total_weight` and `pillars` are always replaced on success.
    /// - Empty `end_hash` or `prev_hash` in the protobuf leaves the receiver's existing field
    ///   untouched.
    /// - Non-empty `end_hash` or `prev_hash` with length != 32 fails with
    ///   `TypeError::InvalidHashSize`.
    pub fn unmarshal_into(&mut self, buf: &[u8]) -> Result<(), ConsensusError> {
        let pb = ConsensusPointProto::decode_go(buf)?;

        if !pb.end_hash.is_empty() {
            self.end_hash.set_bytes(&pb.end_hash)?;
        }
        if !pb.prev_hash.is_empty() {
            self.prev_hash.set_bytes(&pb.prev_hash)?;
        }

        self.total_weight = minimal_be_bytes_to_bigint(&pb.total_weight);
        let mut pillars = HashMap::with_capacity(pb.content.len());
        for v in pb.content {
            pillars.insert(
                v.name,
                ProducerDetail {
                    expected_num: v.expected_num,
                    factual_num: v.factual_num,
                    weight: minimal_be_bytes_to_bigint(&v.weight),
                },
            );
        }
        self.pillars = pillars;
        Ok(())
    }

    /// Decodes a `ConsensusPointProto` wire payload into a fresh [`Point`] (where absent
    /// `prev_hash`/`end_hash` default to [`Hash::ZERO`]).
    pub fn unmarshal(buf: &[u8]) -> Result<Self, ConsensusError> {
        let mut pt = Self::default();
        pt.unmarshal_into(buf)?;
        Ok(pt)
    }

    /// Merges `left` — the point of the immediately preceding range (`left.end_hash == self.prev_hash`)
    /// — into `self`, extending the range back to `left.prev_hash` and summing counts and weights
    /// (`Point.LeftAppend`).
    pub fn left_append(&mut self, left: &Point) -> Result<(), ConsensusError> {
        if left.end_hash != self.prev_hash {
            return Err(ConsensusError::PointMergeMismatch(Box::new(
                PointMergeMismatchDetails {
                    left_prev: left.prev_hash,
                    left_end: left.end_hash,
                    right_prev: self.prev_hash,
                    right_end: self.end_hash,
                },
            )));
        }

        self.prev_hash = left.prev_hash;
        self.total_weight += &left.total_weight;

        for (k, v) in &left.pillars {
            match self.pillars.get_mut(k) {
                None => {
                    self.pillars.insert(k.clone(), v.copy_detail());
                }
                Some(existing) => {
                    existing.merge(v);
                }
            }
        }

        Ok(())
    }
}

impl Serialize for Point {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct RawBigInt<'a>(&'a BigInt);
        impl Serialize for RawBigInt<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serialize_bigint_json_number(self.0, serializer)
            }
        }

        let mut s = serializer.serialize_struct("Point", 4)?;
        s.serialize_field("PrevHash", &self.prev_hash)?;
        s.serialize_field("EndHash", &self.end_hash)?;
        s.serialize_field("Pillars", &self.pillars)?;
        s.serialize_field("TotalWeight", &RawBigInt(&self.total_weight))?;
        s.end()
    }
}

/// Convenience constructor mirroring Go `storage.NewEmptyPoint`.
pub fn new_empty_point(proof_hash: Hash) -> Point {
    Point::new_empty(proof_hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_json_and_producer_detail_ops() {
        let h0 = Hash::new(b"j0");
        let h1 = Hash::new(b"j1");
        let mut pt = new_empty_point(h0);
        assert!(pt.is_empty());
        pt.end_hash = h1;
        assert!(!pt.is_empty());

        let mut d = ProducerDetail::new(3, 2, BigInt::from(100));
        d.add_num(1, 2);
        assert_eq!(d.expected_num, 4);
        assert_eq!(d.factual_num, 4);
        assert_eq!(d.weight, BigInt::from(100));

        let d2 = ProducerDetail::new(5, 3, BigInt::from(250));
        d.merge(&d2);
        assert_eq!(d, ProducerDetail::new(9, 7, BigInt::from(350)));

        pt.pillars.insert("alpha".to_string(), d);
        pt.total_weight = BigInt::from(350);

        let j = pt.json();
        assert!(j.contains(r#""PrevHash""#));
        assert!(j.contains(r#""EndHash""#));
        assert!(j.contains(r#""TotalWeight":350"#));
        assert!(j.contains(r#""ExpectedNum":9"#));
        assert!(j.contains(r#""FactualNum":7"#));
        assert!(j.contains(r#""Weight":350"#));
    }

    #[test]
    fn point_unmarshal_empty_and_invalid_prev_hash() {
        let decoded = Point::unmarshal(&[]).unwrap();
        assert_eq!(decoded.prev_hash, Hash::ZERO);
        assert_eq!(decoded.end_hash, Hash::ZERO);
        assert_eq!(decoded.total_weight, BigInt::ZERO);
        assert!(decoded.pillars.is_empty());
        assert!(decoded.is_empty());

        // Tag 1 (prevHash) with 4 bytes -> "error hash size 4"
        let bad_prev = ConsensusPointProto {
            prev_hash: vec![1, 2, 3, 4],
            end_hash: Vec::new(),
            total_weight: Vec::new(),
            content: Vec::new(),
        };
        let err = Point::unmarshal(&bad_prev.encode_to_vec()).unwrap_err();
        assert_eq!(err.to_string(), "error hash size 4");
    }

    #[test]
    fn point_unmarshal_skips_mismatched_wire_types_like_go() {
        // 0800: tag 1 (prevHash, expected LengthDelimited) encoded as Varint 0 -> skipped cleanly.
        let p1 = Point::unmarshal(&hex::decode("0800").unwrap()).expect("0800 must decode");
        assert_eq!(p1.prev_hash, Hash::ZERO);
        assert_eq!(p1.end_hash, Hash::ZERO);
        assert_eq!(p1.total_weight, BigInt::ZERO);
        assert!(p1.pillars.is_empty());

        // 220412020000: tag 4 (content) len 4 -> inner tag 2 (factualNum, expected fixed32)
        // encoded as LengthDelimited [0x00, 0x00] -> skipped cleanly, producing 1 zero detail.
        let p2 = Point::unmarshal(&hex::decode("220412020000").unwrap())
            .expect("220412020000 must decode");
        assert_eq!(p2.pillars.len(), 1);
        assert_eq!(
            p2.pillars.get(""),
            Some(&ProducerDetail::new(0, 0, BigInt::ZERO))
        );

        // Mismatched wire types on tags 2 (endHash=varint), 3 (totalWeight=fixed64), 4 (content=fixed32)
        // alongside a valid content entry are skipped while preserving valid fields.
        let mut mixed = hex::decode("10011900000000000000002500000000").unwrap();
        let valid_content = ConsensusPointProto {
            prev_hash: Vec::new(),
            end_hash: Vec::new(),
            total_weight: vec![0x2a],
            content: vec![ProducerDetailProto {
                name: "ok".to_string(),
                factual_num: 3,
                expected_num: 4,
                weight: vec![0x2a],
            }],
        };
        mixed.extend_from_slice(&valid_content.encode_to_vec());
        let p3 = Point::unmarshal(&mixed).expect("mixed mismatched + valid fields must decode");
        assert_eq!(p3.total_weight, BigInt::from(42));
        assert_eq!(
            p3.pillars.get("ok"),
            Some(&ProducerDetail::new(4, 3, BigInt::from(42)))
        );
    }
}
