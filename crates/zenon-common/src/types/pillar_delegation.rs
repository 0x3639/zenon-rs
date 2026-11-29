//! Consensus pillar delegation weights, backer breakdowns, sorting, and merge/reduce operations.
//!
//! 1:1 port of Go `common/types/pillar_delegation.go`.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;

use num_bigint::BigInt;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

use super::address::Address;

/// A pillar's delegated weight as seen by the consensus election.
///
/// JSON encoding matches Go's exact `types.PillarDelegation` struct:
/// `{"Name":"...","Producing":"z1...","Weight":<decimal_number>}`.
/// Deserialization matches Go `encoding/json` (case-insensitive keys, missing/`null` fields
/// default to zero, unquoted arbitrary-precision integer `Weight`, quoted strings rejected).
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct PillarDelegation {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Producing")]
    pub producing: Address,
    #[serde(rename = "Weight", serialize_with = "serialize_bigint_json_number")]
    pub weight: BigInt,
}

impl Default for PillarDelegation {
    fn default() -> Self {
        Self {
            name: String::new(),
            producing: Address::ZERO,
            weight: BigInt::ZERO,
        }
    }
}

struct OptBigIntJsonNumber(Option<BigInt>);

impl<'de> Deserialize<'de> for OptBigIntJsonNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: Box<RawValue> = Deserialize::deserialize(deserializer)?;
        let trimmed = raw.get().trim();
        // Match Go `encoding/json` + `(*big.Int).UnmarshalJSON`:
        // `null` is a no-op (`None`), unquoted decimal integers of arbitrary precision are
        // accepted, and quoted JSON strings (e.g. `"1000"`) MUST be rejected.
        if trimmed == "null" {
            return Ok(Self(None));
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
        let parsed = BigInt::parse_bytes(trimmed.as_bytes(), 10).ok_or_else(|| {
            serde::de::Error::custom(format!("invalid BigInt JSON value: {trimmed}"))
        })?;
        Ok(Self(Some(parsed)))
    }
}

impl<'de> Deserialize<'de> for PillarDelegation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PillarDelegationVisitor;

        impl<'de> Visitor<'de> for PillarDelegationVisitor {
            type Value = PillarDelegation;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a PillarDelegation JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(PillarDelegation::default())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(PillarDelegation::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name = String::new();
                let mut producing = Address::ZERO;
                let mut weight = BigInt::ZERO;
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("name") {
                        if let Some(n) = map.next_value::<Option<String>>()? {
                            name = n;
                        }
                    } else if key.eq_ignore_ascii_case("producing") {
                        if let Some(a) = map.next_value::<Option<Address>>()? {
                            producing = a;
                        }
                    } else if key.eq_ignore_ascii_case("weight") {
                        if let Some(w) = map.next_value::<OptBigIntJsonNumber>()?.0 {
                            weight = w;
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(PillarDelegation {
                    name,
                    producing,
                    weight,
                })
            }
        }

        deserializer.deserialize_any(PillarDelegationVisitor)
    }
}

impl PillarDelegation {
    /// Creates a new `PillarDelegation`.
    pub fn new(name: impl Into<String>, producing: Address, weight: BigInt) -> Self {
        Self {
            name: name.into(),
            producing,
            weight,
        }
    }
}

impl fmt::Display for PillarDelegation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.weight)
    }
}

/// Extends [`PillarDelegation`] with the per-backer address breakdown of delegated amounts.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PillarDelegationDetail {
    pub delegation: PillarDelegation,
    pub backers: HashMap<Address, BigInt>,
}

impl PillarDelegationDetail {
    /// Creates a new `PillarDelegationDetail`.
    pub fn new(
        name: impl Into<String>,
        producing: Address,
        weight: BigInt,
        backers: HashMap<Address, BigInt>,
    ) -> Self {
        Self {
            delegation: PillarDelegation::new(name, producing, weight),
            backers,
        }
    }

    /// Adds `other`'s weight and per-backer amounts into `self` in place without mutating `other`.
    pub fn merge(&mut self, other: &PillarDelegationDetail) {
        self.delegation.weight += &other.delegation.weight;
        for (addr, amount) in &other.backers {
            self.backers
                .entry(*addr)
                .and_modify(|existing| *existing += amount)
                .or_insert_with(|| amount.clone());
        }
    }

    /// Divides `weight` and every backer amount by `count` using truncated integer division
    /// (`Quo`, matching Go's `(*big.Int).Quo`).
    pub fn reduce(&mut self, count: i64) {
        let divisor = BigInt::from(count);
        self.delegation.weight = &self.delegation.weight / &divisor;
        for amount in self.backers.values_mut() {
            *amount = &*amount / &divisor;
        }
    }
}

/// Comparator ordering descending by `weight`, breaking ties ascending by `name`
/// (matching Go `SortPDByWeight` / `SortPDDByWeight`).
pub fn cmp_pillar_delegation_by_weight(a: &PillarDelegation, b: &PillarDelegation) -> Ordering {
    match b.weight.cmp(&a.weight) {
        Ordering::Equal => a.name.cmp(&b.name),
        other => other,
    }
}

/// Sorts [`PillarDelegation`] entries descending by weight, then ascending by name.
pub fn sort_pd_by_weight(slice: &mut [PillarDelegation]) {
    slice.sort_by(cmp_pillar_delegation_by_weight);
}

/// Sorts [`PillarDelegationDetail`] entries descending by weight, then ascending by name.
pub fn sort_pdd_by_weight(slice: &mut [PillarDelegationDetail]) {
    slice.sort_by(|a, b| cmp_pillar_delegation_by_weight(&a.delegation, &b.delegation));
}

/// Drops per-backer maps to convert [`PillarDelegationDetail`] entries into [`PillarDelegation`]s.
pub fn to_pillar_delegation(details: &[PillarDelegationDetail]) -> Vec<PillarDelegation> {
    details.iter().map(|d| d.delegation.clone()).collect()
}

fn serialize_bigint_json_number<S: Serializer>(
    value: &BigInt,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let raw = RawValue::from_string(value.to_string()).map_err(serde::ser::Error::custom)?;
    raw.serialize(serializer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{BIG_1, BIG_P256, BIG_P256_M1};

    #[test]
    fn pillar_delegation_sort_and_json() {
        let a1 = Address::ZERO;
        let mut items = vec![
            PillarDelegation::new("Beta", a1, BigInt::from(500)),
            PillarDelegation::new("Alpha", a1, BigInt::from(500)),
            PillarDelegation::new("Gamma", a1, BigInt::from(1000)),
            PillarDelegation::new("Delta", a1, BigInt::from(0)),
        ];
        sort_pd_by_weight(&mut items);
        let names: Vec<&str> = items.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["Gamma", "Alpha", "Beta", "Delta"]);

        let json = serde_json::to_string(&items[0]).unwrap();
        assert_eq!(
            json,
            r#"{"Name":"Gamma","Producing":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","Weight":1000}"#
        );
        let back: PillarDelegation = serde_json::from_str(&json).unwrap();
        assert_eq!(back, items[0]);
    }

    #[test]
    fn pillar_delegation_json_roundtrip_arbitrary_precision() {
        let i128_max_plus_1 = BigInt::from(i128::MAX) + &*BIG_1;
        let cases = [
            BigInt::from(0),
            BigInt::from(-42),
            i128_max_plus_1,
            BigInt::from(u128::MAX),
            BIG_P256_M1.clone(),
            BIG_P256.clone(),
        ];
        for weight in cases {
            let pd = PillarDelegation::new("HugePillar", Address::ZERO, weight.clone());
            let json = serde_json::to_string(&pd).unwrap();
            // Must emit unquoted JSON number matching Go `encoding/json` + `(*big.Int).MarshalJSON`.
            let expected = format!(
                r#"{{"Name":"HugePillar","Producing":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","Weight":{weight}}}"#
            );
            assert_eq!(json, expected);
            let roundtrip: PillarDelegation = serde_json::from_str(&json).unwrap();
            assert_eq!(roundtrip, pd);
        }

        // L1: Quoted decimal strings MUST be rejected (matching Go `encoding/json` `*big.Int`).
        let quoted = format!(
            r#"{{"Name":"Quoted","Producing":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","Weight":"{}"}}"#,
            *BIG_P256_M1
        );
        assert!(serde_json::from_str::<PillarDelegation>(&quoted).is_err());

        // `null` weight decodes as zero (matching Go `null` no-op).
        let null_weight = r#"{"Name":"NullW","Producing":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","Weight":null}"#;
        let parsed: PillarDelegation = serde_json::from_str(null_weight).unwrap();
        assert_eq!(parsed.weight, BigInt::ZERO);

        // N6: Case-insensitive keys, missing `Weight` -> 0, unknown keys ignored, top-level `null` -> default.
        let lower_missing = r#"{"name":"LowerPillar","producing":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg","extra":1}"#;
        let parsed_lower: PillarDelegation = serde_json::from_str(lower_missing).unwrap();
        assert_eq!(parsed_lower.name, "LowerPillar");
        assert_eq!(
            parsed_lower.producing,
            crate::types::address::PILLAR_CONTRACT
        );
        assert_eq!(parsed_lower.weight, BigInt::ZERO);

        let mixed_keys = format!(
            r#"{{"nAmE":"Mixed","PRODUCING":"{}","wEiGhT":{}}}"#,
            crate::types::address::PILLAR_CONTRACT,
            *BIG_P256_M1
        );
        let parsed_mixed: PillarDelegation = serde_json::from_str(&mixed_keys).unwrap();
        assert_eq!(parsed_mixed.name, "Mixed");
        assert_eq!(parsed_mixed.weight, *BIG_P256_M1);

        assert_eq!(
            serde_json::from_str::<PillarDelegation>("null").unwrap(),
            PillarDelegation::default()
        );
        assert_eq!(
            serde_json::from_str::<Option<PillarDelegation>>("null").unwrap(),
            None
        );
    }
}
