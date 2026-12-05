//! Pillar statistics surface of the consensus module (`consensus/api/pillar_stats.go`).
//!
//! Defines per-epoch production statistics types ([`EpochPillarStats`], [`EpochStats`]) and
//! the [`PillarReader`] trait consumed by the VM, RPC layer, and consensus cache.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use zenon_common::math::I512;
use zenon_common::ticker::Ticker;
use zenon_common::types::PillarDelegationDetail;

use crate::error::ConsensusError;

/// Serializes an [`I512`] as an unquoted arbitrary-precision JSON integer,
/// matching Go's `encoding/json` + `(*big.Int).MarshalJSON`.
pub(crate) fn serialize_i512_json_number<S: Serializer>(
    value: &I512,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let raw = RawValue::from_string(value.to_dec_string()).map_err(serde::ser::Error::custom)?;
    raw.serialize(serializer)
}

/// Deserializes a JSON integer (or `null` -> `None`) into `Option<I512>`,
/// rejecting quoted strings to match Go's `encoding/json` + `(*big.Int).UnmarshalJSON`.
pub(crate) struct OptI512JsonNumber(pub Option<I512>);

impl<'de> Deserialize<'de> for OptI512JsonNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: Box<RawValue> = Deserialize::deserialize(deserializer)?;
        let trimmed = raw.get().trim();
        if trimmed == "null" {
            return Ok(Self(None));
        }
        if trimmed.starts_with('"') {
            return Err(serde::de::Error::custom(format!(
                "I512 JSON field must be an unquoted integer, got string: {trimmed}"
            )));
        }
        let check = trimmed.strip_prefix('-').unwrap_or(trimmed);
        if check.is_empty() || !check.bytes().all(|b| b.is_ascii_digit()) {
            return Err(serde::de::Error::custom(format!(
                "invalid I512 JSON value: {trimmed}"
            )));
        }
        let parsed = I512::from_dec_str(trimmed)
            .map_err(|_| serde::de::Error::custom(format!("invalid I512 JSON value: {trimmed}")))?;
        Ok(Self(Some(parsed)))
    }
}

/// One pillar's production record for one epoch (`api.EpochPillarStats`).
///
/// Note: `expected_block_num` intentionally serializes as `"exceptedBlockNum"` to preserve
/// Go wire compatibility (`consensus/api/pillar_stats.go:18`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EpochPillarStats {
    pub epoch: u64,
    pub block_num: u64,
    /// Wire JSON tag is `"exceptedBlockNum"` (misspelling kept for Go compatibility).
    pub expected_block_num: u64,
    pub weight: I512,
    pub name: String,
}

impl Serialize for EpochPillarStats {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct RawI512(I512);
        impl Serialize for RawI512 {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serialize_i512_json_number(&self.0, serializer)
            }
        }

        let mut s = serializer.serialize_struct("EpochPillarStats", 5)?;
        s.serialize_field("epoch", &self.epoch)?;
        s.serialize_field("blockNum", &self.block_num)?;
        s.serialize_field("exceptedBlockNum", &self.expected_block_num)?;
        s.serialize_field("weight", &RawI512(self.weight))?;
        s.serialize_field("name", &self.name)?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for EpochPillarStats {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EpochPillarStatsVisitor;

        impl<'de> Visitor<'de> for EpochPillarStatsVisitor {
            type Value = EpochPillarStats;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an EpochPillarStats JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(EpochPillarStats::default())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(EpochPillarStats::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = EpochPillarStats::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("epoch") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            out.epoch = v;
                        }
                    } else if key.eq_ignore_ascii_case("blockNum") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            out.block_num = v;
                        }
                    } else if key.eq_ignore_ascii_case("exceptedBlockNum") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            out.expected_block_num = v;
                        }
                    } else if key.eq_ignore_ascii_case("weight") {
                        if let Some(v) = map.next_value::<OptI512JsonNumber>()?.0 {
                            out.weight = v;
                        }
                    } else if key.eq_ignore_ascii_case("name") {
                        if let Some(v) = map.next_value::<Option<String>>()? {
                            out.name = v;
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(out)
            }
        }

        deserializer.deserialize_any(EpochPillarStatsVisitor)
    }
}

/// Aggregates the production statistics of all pillars for one epoch (`api.EpochStats`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EpochStats {
    pub epoch: u64,
    pub pillars: HashMap<String, EpochPillarStats>,
    pub total_weight: I512,
    /// Total number of blocks generated in an epoch.
    pub total_blocks: u64,
}

impl Serialize for EpochStats {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct RawI512(I512);
        impl Serialize for RawI512 {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serialize_i512_json_number(&self.0, serializer)
            }
        }

        let mut s = serializer.serialize_struct("EpochStats", 4)?;
        s.serialize_field("epoch", &self.epoch)?;
        s.serialize_field("pillars", &self.pillars)?;
        s.serialize_field("totalWeight", &RawI512(self.total_weight))?;
        s.serialize_field("totalBlocks", &self.total_blocks)?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for EpochStats {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EpochStatsVisitor;

        impl<'de> Visitor<'de> for EpochStatsVisitor {
            type Value = EpochStats;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an EpochStats JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(EpochStats::default())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(EpochStats::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = EpochStats::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("epoch") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            out.epoch = v;
                        }
                    } else if key.eq_ignore_ascii_case("pillars") {
                        if let Some(v) =
                            map.next_value::<Option<HashMap<String, EpochPillarStats>>>()?
                        {
                            out.pillars = v;
                        }
                    } else if key.eq_ignore_ascii_case("totalWeight") {
                        if let Some(v) = map.next_value::<OptI512JsonNumber>()?.0 {
                            out.total_weight = v;
                        }
                    } else if key.eq_ignore_ascii_case("totalBlocks") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            out.total_blocks = v;
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(out)
            }
        }

        deserializer.deserialize_any(EpochStatsVisitor)
    }
}

/// Reads pillar statistics computed by the consensus module at a particular chain state
/// (`api.PillarReader`).
pub trait PillarReader: Send + Sync {
    /// Returns the delegated weight of every pillar, keyed by pillar name.
    fn get_pillar_weights(&self) -> Result<HashMap<String, I512>, ConsensusError>;

    /// Returns the 24-hour epoch ticker anchored at genesis.
    fn epoch_ticker(&self) -> Arc<dyn Ticker>;

    /// Returns production statistics for `epoch`, or `Ok(None)` if the epoch has not started.
    fn epoch_stats(&self, epoch: u64) -> Result<Option<EpochStats>, ConsensusError>;

    /// Returns each pillar's delegations averaged over `epoch`.
    fn get_pillar_delegations_by_epoch(
        &self,
        epoch: u64,
    ) -> Result<HashMap<String, PillarDelegationDetail>, ConsensusError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_stats_json_wire_tag_and_i512_parity() {
        let mut pillars = HashMap::new();
        let w = I512::from_i128(100_000_000_000_000_000_000i128);
        pillars.insert(
            "pillar-a".to_string(),
            EpochPillarStats {
                epoch: 3,
                block_num: 12,
                expected_block_num: 15,
                weight: w,
                name: "pillar-a".to_string(),
            },
        );
        let stats = EpochStats {
            epoch: 3,
            pillars,
            total_weight: w,
            total_blocks: 12,
        };

        let json = serde_json::to_string(&stats).unwrap();
        assert!(json.contains(r#""exceptedBlockNum":15"#));
        assert!(json.contains(r#""weight":100000000000000000000"#));
        assert!(json.contains(r#""totalWeight":100000000000000000000"#));

        let decoded: EpochStats = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, stats);

        // Quoted weight strings MUST be rejected (Go encoding/json parity).
        let quoted = r#"{"epoch":3,"blockNum":1,"exceptedBlockNum":2,"weight":"100","name":"a"}"#;
        assert!(serde_json::from_str::<EpochPillarStats>(quoted).is_err());

        // Null weight defaults cleanly to zero.
        let nulled = r#"{"epoch":3,"blockNum":1,"exceptedBlockNum":2,"weight":null,"name":"a"}"#;
        let parsed: EpochPillarStats = serde_json::from_str(nulled).unwrap();
        assert_eq!(parsed.weight, I512::ZERO);
    }
}
