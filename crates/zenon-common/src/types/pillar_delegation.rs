//! Consensus pillar delegation weights, backer breakdowns, sorting, and merge/reduce operations.
//!
//! 1:1 port of Go `common/types/pillar_delegation.go` onto stack-allocated [`I512`]
//! (`docs/NUMERIC_BOUNDS.md` §2.1 rows 5–8: `<= 288 * U256::MAX` = 265b fits cleanly in 512b).

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

use crate::math::I512;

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
    #[serde(rename = "Weight", serialize_with = "serialize_i512_json_number")]
    pub weight: I512,
}

impl Default for PillarDelegation {
    fn default() -> Self {
        Self {
            name: String::new(),
            producing: Address::ZERO,
            weight: I512::ZERO,
        }
    }
}

struct OptI512JsonNumber(Option<I512>);

impl<'de> Deserialize<'de> for OptI512JsonNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: Box<RawValue> = Deserialize::deserialize(deserializer)?;
        let trimmed = raw.get().trim();
        // Match Go `encoding/json` + `(*big.Int).UnmarshalJSON`:
        // `null` is a no-op (`None`), unquoted decimal integers are accepted, and quoted JSON
        // strings (e.g. `"1000"`) MUST be rejected.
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
        let parsed = I512::from_dec_str(trimmed).map_err(|_| {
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
                let mut weight = I512::ZERO;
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
                        if let Some(w) = map.next_value::<OptI512JsonNumber>()?.0 {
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
    pub fn new(name: impl Into<String>, producing: Address, weight: I512) -> Self {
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
    pub backers: HashMap<Address, I512>,
}

impl PillarDelegationDetail {
    /// Creates a new `PillarDelegationDetail`.
    pub fn new(
        name: impl Into<String>,
        producing: Address,
        weight: I512,
        backers: HashMap<Address, I512>,
    ) -> Self {
        Self {
            delegation: PillarDelegation::new(name, producing, weight),
            backers,
        }
    }

    /// Adds `other`'s weight and per-backer amounts into `self` in place without mutating `other`.
    ///
    /// # Panics
    /// Panics on `I512` overflow (unreachable for `<= 288` ticks of `U256` weights; hard error
    /// per `docs/NUMERIC_BOUNDS.md` §2.1 rows 5–6).
    pub fn merge(&mut self, other: &PillarDelegationDetail) {
        self.delegation.weight = self
            .delegation
            .weight
            .checked_add(other.delegation.weight)
            .expect("pillar delegation weight overflow");
        for (addr, &amount) in &other.backers {
            self.backers
                .entry(*addr)
                .and_modify(|existing| {
                    *existing = existing
                        .checked_add(amount)
                        .expect("pillar delegation backer weight overflow");
                })
                .or_insert(amount);
        }
    }

    /// Divides `weight` and every backer amount by `count` using truncated integer division
    /// (`Quo`, matching Go's `(*big.Int).Quo`).
    ///
    /// # Panics
    /// Panics if `count == 0`.
    pub fn reduce(&mut self, count: i64) {
        let divisor = I512::from_i64(count);
        self.delegation.weight = self
            .delegation
            .weight
            .trunc_div(divisor)
            .expect("pillar delegation reduce division by zero");
        for amount in self.backers.values_mut() {
            *amount = amount
                .trunc_div(divisor)
                .expect("pillar delegation reduce division by zero");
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

fn serialize_i512_json_number<S: Serializer>(
    value: &I512,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let raw = RawValue::from_string(value.to_dec_string()).map_err(serde::ser::Error::custom)?;
    raw.serialize(serializer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{U256_MAX, U512, U512_P256};

    #[test]
    fn pillar_delegation_sort_and_json() {
        let a1 = Address::ZERO;
        let mut items = vec![
            PillarDelegation::new("Beta", a1, I512::from_u64(500)),
            PillarDelegation::new("Alpha", a1, I512::from_u64(500)),
            PillarDelegation::new("Gamma", a1, I512::from_u64(1000)),
            PillarDelegation::new("Delta", a1, I512::ZERO),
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
        let i128_max_plus_1 = I512::from_i128(i128::MAX).checked_add(I512::ONE).unwrap();
        let u256_max = I512::from_uint(U256_MAX.widen::<8>());
        let p256 = I512::from_uint(U512_P256);
        let cases = [
            I512::ZERO,
            I512::from_i64(-42),
            i128_max_plus_1,
            I512::from_uint(U512::from_u128(u128::MAX)),
            u256_max,
            p256,
        ];
        for weight in cases {
            let pd = PillarDelegation::new("HugePillar", Address::ZERO, weight);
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
            r#"{{"Name":"Quoted","Producing":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","Weight":"{u256_max}"}}"#
        );
        assert!(serde_json::from_str::<PillarDelegation>(&quoted).is_err());

        // `null` weight decodes as zero (matching Go `null` no-op).
        let null_weight = r#"{"Name":"NullW","Producing":"z1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqsggv2f","Weight":null}"#;
        let parsed: PillarDelegation = serde_json::from_str(null_weight).unwrap();
        assert_eq!(parsed.weight, I512::ZERO);

        // N6: Case-insensitive keys, missing `Weight` -> 0, unknown keys ignored, top-level `null` -> default.
        let lower_missing = r#"{"name":"LowerPillar","producing":"z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg","extra":1}"#;
        let parsed_lower: PillarDelegation = serde_json::from_str(lower_missing).unwrap();
        assert_eq!(parsed_lower.name, "LowerPillar");
        assert_eq!(
            parsed_lower.producing,
            crate::types::address::PILLAR_CONTRACT
        );
        assert_eq!(parsed_lower.weight, I512::ZERO);

        let mixed_keys = format!(
            r#"{{"nAmE":"Mixed","PRODUCING":"{}","wEiGhT":{u256_max}}}"#,
            crate::types::address::PILLAR_CONTRACT
        );
        let parsed_mixed: PillarDelegation = serde_json::from_str(&mixed_keys).unwrap();
        assert_eq!(parsed_mixed.name, "Mixed");
        assert_eq!(parsed_mixed.weight, u256_max);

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
