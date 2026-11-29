//! `Momentum`, `DetailedMomentum`, and `MomentumTransaction`.
//!
//! 1:1 port of Go `chain/nom/momentum.go`.

use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use prost::Message;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_common::bytes::{join_bytes, uint64_to_bytes};
use zenon_common::crypto::ed25519_verify;
use zenon_common::db::{Commit, DbError, Patch, Transaction};
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{de_proto_hash, pub_key_to_address, Address, Hash, HashHeight};

use crate::account_block::{AccountBlock, MAX_DESCENDANT_DEPTH};
use crate::content::{de_proto_momentum_content, MomentumContent};
use crate::error::NomError;
use crate::json::{
    go_json_key_eq, parse_detailed_momentum_json, parse_momentum_json,
    serialize_bytes_as_b64_string, serialize_bytes_as_nullable_b64,
    serialize_detailed_momentum_json, MergeGoJsonBytes,
};
use crate::proto::MomentumProto;

/// Momentum `version` produced once the Dynamic Plasma spork is enforced; such momentums
/// include `next_fusion_price` and `next_work_price` in [`Momentum::compute_hash`].
pub const DYNAMIC_PLASMA_MOMENTUM_VERSION: u64 = 2;

/// One block of the momentum chain — the consensus ledger that confirms account blocks
/// (`nom.Momentum`).
#[derive(Clone, Debug, Default)]
pub struct Momentum {
    pub version: u64,
    pub chain_identifier: u64,

    pub hash: Hash,
    pub previous_hash: Hash,
    pub height: u64,

    pub timestamp_unix: u64,
    /// Cached [`SystemTime`] derived from `timestamp_unix`; excluded from hash, JSON, Protobuf,
    /// RLP, and equality (`json:"-" rlp:"-"`).
    pub timestamp: Option<SystemTime>,

    pub data: Vec<u8>,
    pub content: MomentumContent,

    pub changes_hash: Hash,

    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,

    /// Added with the Dynamic Plasma spork (`rlp:"optional"`).
    pub next_fusion_price: u64,
    /// Added with the Dynamic Plasma spork (`rlp:"optional"`).
    pub next_work_price: u64,
}

impl PartialEq for Momentum {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version
            && self.chain_identifier == other.chain_identifier
            && self.hash == other.hash
            && self.previous_hash == other.previous_hash
            && self.height == other.height
            && self.timestamp_unix == other.timestamp_unix
            && self.data == other.data
            && self.content == other.content
            && self.changes_hash == other.changes_hash
            && self.public_key == other.public_key
            && self.signature == other.signature
            && self.next_fusion_price == other.next_fusion_price
            && self.next_work_price == other.next_work_price
    }
}

impl Eq for Momentum {}

impl Momentum {
    /// Recomputes the canonical SHA3-256 momentum hash (`Momentum.ComputeHash`).
    ///
    /// Exact preimage order:
    /// 1. `be_u64(version)`
    /// 2. `be_u64(chain_identifier)`
    /// 3. `previous_hash[32]`
    /// 4. `be_u64(height)`
    /// 5. `be_u64(timestamp_unix)`
    /// 6. `SHA3_256(data)[32]` (empty `data` -> `SHA3_256(b"")`)
    /// 7. `content.hash()[32]` (hashed in list order WITHOUT sorting; empty -> `SHA3_256(b"")`)
    /// 8. `changes_hash[32]`
    /// 9. *(ONLY when `version >= DYNAMIC_PLASMA_MOMENTUM_VERSION`)*: `be_u64(next_fusion_price)`,
    ///    `be_u64(next_work_price)`.
    ///
    /// When `version < 2`, `next_fusion_price` and `next_work_price` are ignored even if non-zero.
    /// `public_key` and `signature` are never covered. Neither reads nor mutates `self.hash`.
    pub fn compute_hash(&self) -> Hash {
        let version_b = uint64_to_bytes(self.version);
        let chain_b = uint64_to_bytes(self.chain_identifier);
        let height_b = uint64_to_bytes(self.height);
        let ts_b = uint64_to_bytes(self.timestamp_unix);
        let data_hash = Hash::new(&self.data);
        let content_hash = self.content.hash();

        if self.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION {
            let fusion_b = uint64_to_bytes(self.next_fusion_price);
            let work_b = uint64_to_bytes(self.next_work_price);
            let preimage = join_bytes(&[
                &version_b,
                &chain_b,
                self.previous_hash.bytes(),
                &height_b,
                &ts_b,
                data_hash.bytes(),
                content_hash.bytes(),
                self.changes_hash.bytes(),
                &fusion_b,
                &work_b,
            ]);
            Hash::new(&preimage)
        } else {
            let preimage = join_bytes(&[
                &version_b,
                &chain_b,
                self.previous_hash.bytes(),
                &height_b,
                &ts_b,
                data_hash.bytes(),
                content_hash.bytes(),
                self.changes_hash.bytes(),
            ]);
            Hash::new(&preimage)
        }
    }

    /// Returns the momentum's `(Hash, Height)` identifier (`Momentum.Identifier`).
    #[inline]
    pub const fn identifier(&self) -> HashHeight {
        HashHeight {
            hash: self.hash,
            height: self.height,
        }
    }

    /// Returns the identifier of the preceding momentum (`PreviousHash` at `Height - 1`;
    /// `Momentum.Previous`).
    #[inline]
    pub const fn previous(&self) -> HashHeight {
        HashHeight {
            hash: self.previous_hash,
            height: self.height.wrapping_sub(1),
        }
    }

    /// Returns the pillar address derived from `self.public_key` via `pub_key_to_address`
    /// (`Momentum.Producer`).
    pub fn producer(&self) -> Address {
        pub_key_to_address(&self.public_key)
    }

    /// Returns the momentum's timestamp as [`SystemTime`], computing it from `timestamp_unix`
    /// if the `timestamp` cache has not been populated.
    pub fn timestamp_time(&self) -> SystemTime {
        self.timestamp
            .unwrap_or_else(|| unix_secs_to_system_time(self.timestamp_unix as i64))
    }

    /// Populates derived cached fields (`timestamp` from `timestamp_unix`).
    /// Idempotent (`Momentum.EnsureCache`).
    pub fn ensure_cache(&mut self) {
        if self.timestamp.is_none() {
            self.timestamp = Some(unix_secs_to_system_time(self.timestamp_unix as i64));
        }
    }

    /// Verifies `self.signature` against `self.hash` using `self.public_key`, matching
    /// Go's `wallet.VerifySignature(m.PublicKey, m.Hash.Bytes(), m.Signature)`.
    pub fn verify_signature(&self) -> Result<bool, NomError> {
        if self.public_key.len() != ed25519_dalek::PUBLIC_KEY_LENGTH {
            return Err(NomError::BadPublicKeyLength(self.public_key.len()));
        }
        Ok(ed25519_verify(
            &self.public_key,
            self.hash.bytes(),
            &self.signature,
        ))
    }

    /// Returns `true` iff `self.public_key` is a valid 32-byte Ed25519 public key and
    /// `self.signature` is a valid signature over `self.hash`.
    pub fn is_valid_signature(&self) -> bool {
        self.verify_signature().unwrap_or(false)
    }

    /// Converts the momentum to its protobuf message (`Momentum.Proto`).
    pub fn to_proto(&self) -> MomentumProto {
        MomentumProto {
            version: self.version,
            chain_identifier: self.chain_identifier,
            hash: Some(self.hash.to_proto()),
            previous_hash: Some(self.previous_hash.to_proto()),
            height: self.height,
            timestamp: self.timestamp_unix,
            data: self.data.clone(),
            content: self.content.to_proto(),
            changes_hash: Some(self.changes_hash.to_proto()),
            public_key: self.public_key.clone(),
            signature: self.signature.clone(),
            next_fusion_price: self.next_fusion_price,
            next_work_price: self.next_work_price,
        }
    }

    /// Decodes from `Option<&MomentumProto>` and populates caches via [`Momentum::ensure_cache`]
    /// (`nom.DeProtoMomentum`).
    pub fn from_proto(pb: Option<&MomentumProto>) -> Result<Self, NomError> {
        de_proto_momentum(pb)
    }

    /// Encodes the momentum as Protobuf wire bytes (`Momentum.Serialize`).
    pub fn serialize(&self) -> Result<Vec<u8>, NomError> {
        Ok(self.to_proto().encode_to_vec())
    }

    /// Decodes Protobuf wire bytes produced by [`Momentum::serialize`]
    /// (`nom.DeserializeMomentum`).
    pub fn deserialize(data: &[u8]) -> Result<Self, NomError> {
        deserialize_momentum(data)
    }

    /// Encodes this momentum to compact JSON bytes.
    pub fn marshal_json(&self) -> Result<Vec<u8>, NomError> {
        serde_json::to_vec(self).map_err(|e| NomError::Json(e.to_string()))
    }

    /// Decodes a JSON byte slice into a [`Momentum`] with full Go `encoding/json` parity:
    /// coerces invalid UTF-8 bytes and lone UTF-16 surrogates to `U+FFFD`, supports Unicode
    /// simple case-folding keys, `[]byte` number arrays, top-level `null`, and enforces
    /// Go's `10_000`-delimiter nesting limit iteratively.
    pub fn unmarshal_json(data: &[u8]) -> Result<Self, NomError> {
        parse_momentum_json(data)
    }
}

/// Validates and converts `Option<&MomentumProto>` into [`Momentum`], rebuilding caches via
/// [`Momentum::ensure_cache`] (`nom.DeProtoMomentum`).
pub fn de_proto_momentum(pb: Option<&MomentumProto>) -> Result<Momentum, NomError> {
    let Some(pb) = pb else {
        return Err(NomError::DeProtoNil("momentum"));
    };
    let hash = de_proto_hash(pb.hash.as_ref()).map_err(|source| NomError::DeProtoField {
        field: "hash",
        source: Box::new(source),
    })?;
    let previous_hash =
        de_proto_hash(pb.previous_hash.as_ref()).map_err(|source| NomError::DeProtoField {
            field: "previous hash",
            source: Box::new(source),
        })?;
    let changes_hash =
        de_proto_hash(pb.changes_hash.as_ref()).map_err(|source| NomError::DeProtoField {
            field: "changes hash",
            source: Box::new(source),
        })?;
    let content = de_proto_momentum_content(&pb.content)
        .map_err(|e| NomError::DeProtoContent(Box::new(e)))?;

    let mut m = Momentum {
        version: pb.version,
        chain_identifier: pb.chain_identifier,
        hash,
        previous_hash,
        height: pb.height,
        timestamp_unix: pb.timestamp,
        timestamp: None,
        data: pb.data.clone(),
        content,
        changes_hash,
        public_key: pb.public_key.clone(),
        signature: pb.signature.clone(),
        next_fusion_price: pb.next_fusion_price,
        next_work_price: pb.next_work_price,
    };
    m.ensure_cache();
    Ok(m)
}

/// Decodes Protobuf wire bytes into a [`Momentum`] (`nom.DeserializeMomentum`).
///
/// Uses the Go-parity iterative wire decoder ([`MomentumProto::decode_iterative`]), skipping
/// known tags with mismatched wire types and handling nested unknown groups iteratively.
pub fn deserialize_momentum(data: &[u8]) -> Result<Momentum, NomError> {
    let pb = MomentumProto::decode_iterative(data, MAX_DESCENDANT_DEPTH)?;
    de_proto_momentum(Some(&pb))
}

impl Commit for Momentum {
    fn identifier(&self) -> HashHeight {
        Momentum::identifier(self)
    }

    fn previous(&self) -> HashHeight {
        Momentum::previous(self)
    }

    fn serialize(&self) -> Result<Vec<u8>, DbError> {
        Momentum::serialize(self).map_err(|e| DbError::Other(e.to_string()))
    }
}

struct MomentumDataBytes<'a>(&'a [u8]);
impl Serialize for MomentumDataBytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_bytes_as_b64_string(self.0, serializer)
    }
}

struct MomentumNullableBytes<'a>(&'a [u8]);
impl Serialize for MomentumNullableBytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_bytes_as_nullable_b64(self.0, serializer)
    }
}

impl Serialize for Momentum {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("Momentum", 13)?;
        s.serialize_field("version", &self.version)?;
        s.serialize_field("chainIdentifier", &self.chain_identifier)?;
        s.serialize_field("hash", &self.hash)?;
        s.serialize_field("previousHash", &self.previous_hash)?;
        s.serialize_field("height", &self.height)?;
        s.serialize_field("timestamp", &self.timestamp_unix)?;
        s.serialize_field("data", &MomentumDataBytes(&self.data))?;
        s.serialize_field("content", &self.content)?;
        s.serialize_field("changesHash", &self.changes_hash)?;
        s.serialize_field("publicKey", &MomentumNullableBytes(&self.public_key))?;
        s.serialize_field("signature", &MomentumNullableBytes(&self.signature))?;
        s.serialize_field("nextFusionPrice", &self.next_fusion_price)?;
        s.serialize_field("nextWorkPrice", &self.next_work_price)?;
        s.end()
    }
}

struct MergeMomentum<'a>(&'a mut Momentum);

impl<'de> DeserializeSeed<'de> for MergeMomentum<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct MomentumVisitor<'a>(&'a mut Momentum);

        impl<'de> Visitor<'de> for MomentumVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a Momentum JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                *self.0 = Momentum::default();
                Ok(())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
                *self.0 = Momentum::default();
                Ok(())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                let m = self.0;
                while let Some(key) = map.next_key::<String>()? {
                    if go_json_key_eq(&key, "version") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            m.version = v;
                        }
                    } else if go_json_key_eq(&key, "chainIdentifier") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            m.chain_identifier = v;
                        }
                    } else if go_json_key_eq(&key, "hash") {
                        if let Some(v) = map.next_value::<Option<Hash>>()? {
                            m.hash = v;
                        }
                    } else if go_json_key_eq(&key, "previousHash") {
                        if let Some(v) = map.next_value::<Option<Hash>>()? {
                            m.previous_hash = v;
                        }
                    } else if go_json_key_eq(&key, "height") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            m.height = v;
                        }
                    } else if go_json_key_eq(&key, "timestamp") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            m.timestamp_unix = v;
                        }
                    } else if go_json_key_eq(&key, "data") {
                        map.next_value_seed(MergeGoJsonBytes(&mut m.data))?;
                    } else if go_json_key_eq(&key, "content") {
                        m.content = map.next_value::<MomentumContent>()?;
                    } else if go_json_key_eq(&key, "changesHash") {
                        if let Some(v) = map.next_value::<Option<Hash>>()? {
                            m.changes_hash = v;
                        }
                    } else if go_json_key_eq(&key, "publicKey") {
                        map.next_value_seed(MergeGoJsonBytes(&mut m.public_key))?;
                    } else if go_json_key_eq(&key, "signature") {
                        map.next_value_seed(MergeGoJsonBytes(&mut m.signature))?;
                    } else if go_json_key_eq(&key, "nextFusionPrice") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            m.next_fusion_price = v;
                        }
                    } else if go_json_key_eq(&key, "nextWorkPrice") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            m.next_work_price = v;
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(())
            }
        }

        deserializer.deserialize_any(MomentumVisitor(self.0))
    }
}

/// Note: when driven by `serde_json`, invalid raw UTF-8 bytes and lone UTF-16 surrogates
/// are rejected by `serde_json` before reaching this visitor. Use [`Momentum::unmarshal_json`]
/// for full Go `encoding/json` byte-for-byte parity (including `U+FFFD` replacement on
/// invalid UTF-8 and lone surrogates).
impl<'de> Deserialize<'de> for Momentum {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut m = Momentum::default();
        MergeMomentum(&mut m).deserialize(deserializer)?;
        Ok(m)
    }
}

/// Pairs a [`Momentum`] with the [`Patch`] of momentum-store changes its insertion produces
/// (`nom.MomentumTransaction`).
#[derive(Clone, Debug)]
pub struct MomentumTransaction {
    pub momentum: Momentum,
    pub changes: Option<Patch>,
}

impl MomentumTransaction {
    /// Creates a new `MomentumTransaction`.
    pub fn new(momentum: Momentum, changes: Patch) -> Self {
        Self {
            momentum,
            changes: Some(changes),
        }
    }

    /// Returns the momentum as the transaction's single commit.
    pub fn get_commits(&self) -> Vec<Arc<dyn Commit>> {
        vec![Arc::new(self.momentum.clone())]
    }

    /// Transfers ownership of the patch, clearing the internal reference (`StealChanges`).
    pub fn steal_changes(&mut self) -> Patch {
        self.changes.take().unwrap_or_default()
    }
}

impl Transaction for MomentumTransaction {
    fn get_commits(&self) -> Vec<Arc<dyn Commit>> {
        MomentumTransaction::get_commits(self)
    }

    fn steal_changes(&mut self) -> Patch {
        MomentumTransaction::steal_changes(self)
    }
}

/// Pairs a [`Momentum`] with the full [`AccountBlock`]s it confirms (`nom.DetailedMomentum`).
///
/// JSON keys are `"momentum"` and `"accountBlocks"`. RLP encodes as a strict 2-element list
/// `[Momentum, [AccountBlock, ...]]` (rejecting nil/empty encodings).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetailedMomentum {
    pub momentum: Momentum,
    pub account_blocks: Vec<AccountBlock>,
}

impl DetailedMomentum {
    /// Creates a new `DetailedMomentum`.
    pub fn new(momentum: Momentum, account_blocks: Vec<AccountBlock>) -> Self {
        Self {
            momentum,
            account_blocks,
        }
    }

    /// Encodes this `DetailedMomentum` to compact JSON bytes iteratively (O(1) stack even
    /// when contained [`AccountBlock`]s are deeply nested).
    pub fn marshal_json(&self) -> Result<Vec<u8>, NomError> {
        serialize_detailed_momentum_json(self)
    }

    /// Decodes a JSON byte slice into a [`DetailedMomentum`] iteratively with full Go
    /// `encoding/json` parity: coerces invalid UTF-8 bytes and lone UTF-16 surrogates to
    /// `U+FFFD`, supports Unicode simple case-folding keys, `[]byte` number arrays, top-level
    /// `null`, repeated `"momentum"` merge, and stack-safe nested `AccountBlock` decoding.
    pub fn unmarshal_json(data: &[u8]) -> Result<Self, NomError> {
        parse_detailed_momentum_json(data)
    }
}

impl Serialize for DetailedMomentum {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("DetailedMomentum", 2)?;
        s.serialize_field("momentum", &self.momentum)?;
        s.serialize_field("accountBlocks", &self.account_blocks)?;
        s.end()
    }
}

/// Note: when driven by `serde_json`, invalid raw UTF-8 bytes and lone UTF-16 surrogates
/// are rejected by `serde_json` before reaching this visitor, and nested `AccountBlock`
/// depth is bounded by [`crate::MAX_SERDE_RECURSION_DEPTH`]. Use
/// [`DetailedMomentum::unmarshal_json`] for full Go `encoding/json` byte-for-byte parity.
impl<'de> Deserialize<'de> for DetailedMomentum {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DetailedMomentumVisitor;

        impl<'de> Visitor<'de> for DetailedMomentumVisitor {
            type Value = DetailedMomentum;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a DetailedMomentum JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(DetailedMomentum::default())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(DetailedMomentum::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut momentum = Momentum::default();
                let mut account_blocks = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    if go_json_key_eq(&key, "momentum") {
                        map.next_value_seed(MergeMomentum(&mut momentum))?;
                    } else if go_json_key_eq(&key, "accountBlocks") {
                        if let Some(blocks) = map.next_value::<Option<Vec<AccountBlock>>>()? {
                            account_blocks = blocks;
                        } else {
                            account_blocks.clear();
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(DetailedMomentum {
                    momentum,
                    account_blocks,
                })
            }
        }

        deserializer.deserialize_any(DetailedMomentumVisitor)
    }
}
