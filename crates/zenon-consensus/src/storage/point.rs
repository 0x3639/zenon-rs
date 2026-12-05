//! Consensus `Point` and `ProducerDetail` (`consensus/storage/point.go`).
//!
//! Preserves Go wire semantics:
//! - Minimal big-endian `(*big.Int).Bytes()` for `totalWeight` and per-pillar `weight`
//!   (empty for `0`, never 32-byte padded).
//! - Canonical name-sorted `content` emission on `marshal` (`PORTING.md` §2.1, L5).
//! - Absent/empty `endHash` or `prevHash` on `unmarshal_into` leaves the receiver's existing hash
//!   untouched (decoding into a fresh `Point::default()` yields `Hash::ZERO` without error).
//! - Non-empty `endHash` or `prevHash` with length != 32 fails with `"error hash size N"`.
//! - Fixed-width [`I512`] arithmetic (`docs/NUMERIC_BOUNDS.md` rows 76–77: `<= 288 * U256::MAX`
//!   fits cleanly in 512 bits with zero heap allocations).

use std::collections::HashMap;

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use zenon_common::math::{I512, U512};
use zenon_common::types::Hash;

use crate::error::{ConsensusError, PointMergeMismatchDetails};

use super::proto::{ConsensusPointProto, ProducerDetailProto};

/// Serializes an [`I512`] as an unquoted arbitrary-precision JSON integer, matching Go's
/// `encoding/json` + `(*big.Int).MarshalJSON`.
pub(crate) fn serialize_i512_json_number<S: Serializer>(
    value: &I512,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let raw = RawValue::from_string(value.to_dec_string()).map_err(serde::ser::Error::custom)?;
    raw.serialize(serializer)
}

/// Encodes an [`I512`] as minimal unsigned big-endian magnitude bytes matching Go
/// `(*big.Int).Bytes()` (empty `Vec` for `0`, never 32-byte padded).
pub(crate) fn i512_to_minimal_be_bytes(v: I512) -> Vec<u8> {
    let mut scratch = [0u8; 64];
    v.abs().to_minimal_be(&mut scratch).to_vec()
}

/// Decodes minimal unsigned big-endian bytes matching Go `big.NewInt(0).SetBytes(b)`
/// (empty slice -> `I512::ZERO`, rejecting values whose significant bytes exceed 64 bytes).
pub(crate) fn minimal_be_bytes_to_i512(bytes: &[u8]) -> Result<I512, ConsensusError> {
    let mag = U512::from_be_slice(bytes).ok_or(ConsensusError::WeightOverflow)?;
    Ok(I512::from_uint(mag))
}

/// One pillar's statistics within a [`Point`] (`storage.ProducerDetail`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ProducerDetail {
    pub expected_num: u32,
    pub factual_num: u32,
    pub weight: I512,
}

impl ProducerDetail {
    /// Creates a new `ProducerDetail`.
    #[must_use]
    pub const fn new(expected_num: u32, factual_num: u32, weight: I512) -> Self {
        Self {
            expected_num,
            factual_num,
            weight,
        }
    }

    /// Returns a deep copy (`ProducerDetail.Copy`).
    #[must_use]
    pub fn copy_detail(&self) -> Self {
        self.clone()
    }

    /// Adds `other`'s production counts and weight into `self` (`ProducerDetail.Merge`).
    ///
    /// # Panics
    /// Panics on `I512` weight overflow (unreachable for `<= 288` ticks of `U256` weights;
    /// `docs/NUMERIC_BOUNDS.md` row 76).
    pub fn merge(&mut self, other: &ProducerDetail) {
        self.expected_num = self.expected_num.wrapping_add(other.expected_num);
        self.factual_num = self.factual_num.wrapping_add(other.factual_num);
        self.weight = self
            .weight
            .checked_add(other.weight)
            .expect("producer detail weight overflow");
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
        struct RawI512(I512);
        impl Serialize for RawI512 {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serialize_i512_json_number(&self.0, serializer)
            }
        }

        let mut s = serializer.serialize_struct("ProducerDetail", 3)?;
        s.serialize_field("ExpectedNum", &self.expected_num)?;
        s.serialize_field("FactualNum", &self.factual_num)?;
        s.serialize_field("Weight", &RawI512(self.weight))?;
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
    pub total_weight: I512,
}

impl Point {
    /// Returns a point with no pillar details whose range starts and ends at `proof_hash`
    /// (`storage.NewEmptyPoint`).
    #[must_use]
    pub fn new_empty(proof_hash: Hash) -> Self {
        Self {
            prev_hash: proof_hash,
            end_hash: proof_hash,
            pillars: HashMap::new(),
            total_weight: I512::ZERO,
        }
    }

    /// Reports whether the point covers no momentums (`end_hash == prev_hash`; `Point.IsEmpty`).
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.end_hash == self.prev_hash
    }

    /// Returns the point formatted as compact JSON for logs and debugging (`Point.Json`).
    #[must_use]
    pub fn json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Encodes the point as a deterministic `ConsensusPointProto` wire payload (`Point.Marshal`).
    ///
    /// Pillar entries in `content` are emitted sorted ascending by `name` (deterministic canonical
    /// ordering per `PORTING.md` §2.1). Weights use minimal unsigned big-endian bytes (empty for 0).
    #[must_use]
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
                    weight: i512_to_minimal_be_bytes(v.weight),
                });
            }
        }

        let pb = ConsensusPointProto {
            prev_hash: self.prev_hash.bytes().to_vec(),
            end_hash: self.end_hash.bytes().to_vec(),
            total_weight: i512_to_minimal_be_bytes(self.total_weight),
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

        // Exact Go `point.go` order: `EndHash` is assigned before `PrevHash` is validated, so a
        // bad `PrevHash` after a good `EndHash` leaves `EndHash` already updated (as in Go).
        if !pb.end_hash.is_empty() {
            self.end_hash.set_bytes(&pb.end_hash)?;
        }
        if !pb.prev_hash.is_empty() {
            self.prev_hash.set_bytes(&pb.prev_hash)?;
        }

        let total_weight = minimal_be_bytes_to_i512(&pb.total_weight)?;
        let mut pillars = HashMap::with_capacity(pb.content.len());
        for v in pb.content {
            let weight = minimal_be_bytes_to_i512(&v.weight)?;
            pillars.insert(
                v.name,
                ProducerDetail {
                    expected_num: v.expected_num,
                    factual_num: v.factual_num,
                    weight,
                },
            );
        }

        self.total_weight = total_weight;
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

        let new_total = self
            .total_weight
            .checked_add(left.total_weight)
            .ok_or(ConsensusError::WeightOverflow)?;

        // Pre-validate every overlapping pillar weight addition so overflow leaves `self` untouched.
        for (k, v) in &left.pillars {
            if let Some(existing) = self.pillars.get(k) {
                if existing.weight.checked_add(v.weight).is_none() {
                    return Err(ConsensusError::WeightOverflow);
                }
            }
        }

        self.prev_hash = left.prev_hash;
        self.total_weight = new_total;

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
        struct RawI512(I512);
        impl Serialize for RawI512 {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serialize_i512_json_number(&self.0, serializer)
            }
        }

        let mut s = serializer.serialize_struct("Point", 4)?;
        s.serialize_field("PrevHash", &self.prev_hash)?;
        s.serialize_field("EndHash", &self.end_hash)?;
        s.serialize_field("Pillars", &self.pillars)?;
        s.serialize_field("TotalWeight", &RawI512(self.total_weight))?;
        s.end()
    }
}

/// Convenience constructor mirroring Go `storage.NewEmptyPoint`.
#[must_use]
pub fn new_empty_point(proof_hash: Hash) -> Point {
    Point::new_empty(proof_hash)
}

#[cfg(test)]
mod tests {
    use zenon_common::encoding::hex::decode_hex;

    use super::*;

    #[test]
    fn point_json_and_producer_detail_ops() {
        let h0 = Hash::new(b"j0");
        let h1 = Hash::new(b"j1");
        let mut pt = new_empty_point(h0);
        assert!(pt.is_empty());
        pt.end_hash = h1;
        assert!(!pt.is_empty());

        let mut d = ProducerDetail::new(3, 2, I512::from_u64(100));
        d.add_num(1, 2);
        assert_eq!(d.expected_num, 4);
        assert_eq!(d.factual_num, 4);
        assert_eq!(d.weight, I512::from_u64(100));

        let d2 = ProducerDetail::new(5, 3, I512::from_u64(250));
        d.merge(&d2);
        assert_eq!(d, ProducerDetail::new(9, 7, I512::from_u64(350)));

        pt.pillars.insert("alpha".to_string(), d);
        pt.total_weight = I512::from_u64(350);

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
        assert_eq!(decoded.total_weight, I512::ZERO);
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

        // > 64 significant weight bytes fail cleanly with WeightOverflow (never panic).
        let huge_weight = ConsensusPointProto {
            prev_hash: Vec::new(),
            end_hash: Vec::new(),
            total_weight: vec![0x01; 65],
            content: Vec::new(),
        };
        assert!(matches!(
            Point::unmarshal(&huge_weight.encode_to_vec()),
            Err(ConsensusError::WeightOverflow)
        ));
    }

    #[test]
    fn point_unmarshal_skips_mismatched_wire_types_like_go() {
        // 0800: tag 1 (prevHash, expected LengthDelimited) encoded as Varint 0 -> skipped cleanly.
        let p1 = Point::unmarshal(&decode_hex("0800").unwrap()).expect("0800 must decode");
        assert_eq!(p1.prev_hash, Hash::ZERO);
        assert_eq!(p1.end_hash, Hash::ZERO);
        assert_eq!(p1.total_weight, I512::ZERO);
        assert!(p1.pillars.is_empty());

        // 220412020000: tag 4 (content) len 4 -> inner tag 2 (factualNum, expected fixed32)
        // encoded as LengthDelimited [0x00, 0x00] -> skipped cleanly, producing 1 zero detail.
        let p2 = Point::unmarshal(&decode_hex("220412020000").unwrap())
            .expect("220412020000 must decode");
        assert_eq!(p2.pillars.len(), 1);
        assert_eq!(
            p2.pillars.get(""),
            Some(&ProducerDetail::new(0, 0, I512::ZERO))
        );

        // Mismatched wire types on tags 2 (endHash=varint), 3 (totalWeight=fixed64), 4 (content=fixed32)
        // alongside a valid content entry are skipped while preserving valid fields.
        let mut mixed = decode_hex("10011900000000000000002500000000").unwrap();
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
        assert_eq!(p3.total_weight, I512::from_u64(42));
        assert_eq!(
            p3.pillars.get("ok"),
            Some(&ProducerDetail::new(4, 3, I512::from_u64(42)))
        );
    }

    #[test]
    fn left_append_overflow_is_atomic() {
        let h0 = Hash::new(b"ov0");
        let h1 = Hash::new(b"ov1");
        let h2 = Hash::new(b"ov2");

        let max = I512::from_uint(U512::MAX);
        let mut right = new_empty_point(h1);
        right.end_hash = h2;
        right.total_weight = max;
        let orig = right.clone();

        let mut left = new_empty_point(h0);
        left.end_hash = h1;
        left.total_weight = I512::ONE;

        assert!(matches!(
            right.left_append(&left),
            Err(ConsensusError::WeightOverflow)
        ));
        assert_eq!(right, orig);
    }
}
