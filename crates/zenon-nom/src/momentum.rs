//! `Momentum`, `DetailedMomentum`, and `MomentumTransaction`.
//!
//! 1:1 port of Go `chain/nom/momentum.go`.

use std::time::SystemTime;

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_common::crypto::{ed25519_pubkey_to_address, verify_ed25519};
use zenon_common::go_json::{go_json_key_eq, match_go_field};
use zenon_common::time::unix_secs_to_system_time;
use zenon_common::types::{de_proto_hash, Address, Hash, HashHeight};
use zenon_store::Patch;

use crate::account_block::{AccountBlock, ED25519_PUBLIC_KEY_LENGTH, MAX_DESCENDANT_DEPTH};
use crate::content::{de_proto_momentum_content, MomentumContent, EMPTY_SHA3};
use crate::error::NomError;
use crate::json::{
    merge_opt, parse_detailed_momentum_json, parse_momentum_json, serialize_detailed_momentum_json,
    B64Bytes, GoMapTarget, GoMergeMap, MergeGoJsonBytes, NullableB64Bytes, MOM_JSON_FIELDS,
};
use crate::proto::{encode_momentum_proto_direct, momentum_proto_encoded_len, MomentumProto};

/// Momentum `version` produced once the Dynamic Plasma spork is enforced; such momentums
/// include `next_fusion_price` and `next_work_price` in [`Momentum::compute_hash`].
pub const DYNAMIC_PLASMA_MOMENTUM_VERSION: u64 = 2;

/// One block of the momentum chain — the consensus ledger that confirms account blocks.
#[derive(Clone, Debug, Default)]
pub struct Momentum {
    pub version: u64,
    pub chain_identifier: u64,
    pub hash: Hash,
    pub previous_hash: Hash,
    pub height: u64,
    pub timestamp_unix: u64,
    /// Cached [`SystemTime`] derived from `timestamp_unix`; excluded from hash, wire, and `Eq`.
    pub timestamp: Option<SystemTime>,
    pub data: Vec<u8>,
    pub content: MomentumContent,
    pub changes_hash: Hash,
    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,
    pub next_fusion_price: u64,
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
    /// Recomputes the canonical SHA3-256 momentum hash on a `[u8; 176]` stack buffer.
    /// When `version < 2`, `next_fusion_price` and `next_work_price` are ignored even if non-zero.
    pub fn compute_hash(&self) -> Hash {
        let data_hash = if self.data.is_empty() {
            EMPTY_SHA3
        } else {
            Hash::new(&self.data)
        };
        let content_hash = self.content.hash();

        let mut buf = [0u8; 176];
        buf[0..8].copy_from_slice(&self.version.to_be_bytes());
        buf[8..16].copy_from_slice(&self.chain_identifier.to_be_bytes());
        buf[16..48].copy_from_slice(self.previous_hash.as_bytes());
        buf[48..56].copy_from_slice(&self.height.to_be_bytes());
        buf[56..64].copy_from_slice(&self.timestamp_unix.to_be_bytes());
        buf[64..96].copy_from_slice(data_hash.as_bytes());
        buf[96..128].copy_from_slice(content_hash.as_bytes());
        buf[128..160].copy_from_slice(self.changes_hash.as_bytes());

        if self.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION {
            buf[160..168].copy_from_slice(&self.next_fusion_price.to_be_bytes());
            buf[168..176].copy_from_slice(&self.next_work_price.to_be_bytes());
            Hash::new(&buf)
        } else {
            Hash::new(&buf[..160])
        }
    }

    #[inline]
    pub const fn identifier(&self) -> HashHeight {
        HashHeight {
            hash: self.hash,
            height: self.height,
        }
    }

    #[inline]
    pub const fn previous(&self) -> HashHeight {
        HashHeight {
            hash: self.previous_hash,
            height: self.height.wrapping_sub(1),
        }
    }

    pub fn producer(&self) -> Address {
        ed25519_pubkey_to_address(&self.public_key)
    }

    pub fn timestamp_time(&self) -> SystemTime {
        self.timestamp
            .unwrap_or_else(|| unix_secs_to_system_time(self.timestamp_unix as i64))
    }

    pub fn ensure_cache(&mut self) {
        if self.timestamp.is_none() {
            self.timestamp = Some(unix_secs_to_system_time(self.timestamp_unix as i64));
        }
    }

    pub fn verify_signature(&self) -> Result<bool, NomError> {
        if self.public_key.len() != ED25519_PUBLIC_KEY_LENGTH {
            return Err(NomError::BadPublicKeyLength(self.public_key.len()));
        }
        Ok(verify_ed25519(
            &self.public_key,
            self.hash.bytes(),
            &self.signature,
        ))
    }

    pub fn is_valid_signature(&self) -> bool {
        self.verify_signature().unwrap_or(false)
    }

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

    pub fn from_proto(pb: Option<&MomentumProto>) -> Result<Self, NomError> {
        de_proto_momentum(pb)
    }

    #[must_use]
    pub fn proto_encoded_len(&self) -> usize {
        momentum_proto_encoded_len(self)
    }

    pub fn serialize(&self) -> Result<Vec<u8>, NomError> {
        Ok(encode_momentum_proto_direct(self))
    }

    pub fn deserialize(data: &[u8]) -> Result<Self, NomError> {
        deserialize_momentum(data)
    }

    pub fn marshal_json(&self) -> Result<Vec<u8>, NomError> {
        serde_json::to_vec(self).map_err(|e| NomError::Json(e.to_string()))
    }

    pub fn unmarshal_json(data: &[u8]) -> Result<Self, NomError> {
        parse_momentum_json(data)
    }
}

pub fn de_proto_momentum(pb: Option<&MomentumProto>) -> Result<Momentum, NomError> {
    let Some(pb) = pb else {
        return Err(NomError::DeProtoNil("momentum"));
    };
    let field_err = |field: &'static str| {
        move |source| NomError::DeProtoField {
            field,
            source: Box::new(source),
        }
    };
    let hash = de_proto_hash(pb.hash.as_ref()).map_err(field_err("hash"))?;
    let previous_hash =
        de_proto_hash(pb.previous_hash.as_ref()).map_err(field_err("previous hash"))?;
    let changes_hash =
        de_proto_hash(pb.changes_hash.as_ref()).map_err(field_err("changes hash"))?;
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

pub fn deserialize_momentum(data: &[u8]) -> Result<Momentum, NomError> {
    let pb = MomentumProto::decode_iterative(data, MAX_DESCENDANT_DEPTH)?;
    de_proto_momentum(Some(&pb))
}

/// What identifies a stored momentum, decoded without its content.
///
/// A momentum hash covers the content, so this is a type of its own rather than a [`Momentum`]
/// with empty content: it can be neither hashed nor re-serialized by mistake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MomentumHeader {
    pub hash: Hash,
    pub previous_hash: Hash,
    pub height: u64,
    pub timestamp_unix: u64,
}

/// Decodes the [`MomentumHeader`] of a serialized [`Momentum`] in time independent of how many
/// account headers a decode of its content would allocate (go-zenon-v1
/// `DeserializeMomentumHeaderProto`).
pub fn deserialize_momentum_header(data: &[u8]) -> Result<MomentumHeader, NomError> {
    let pb = MomentumProto::decode_without_content(data, MAX_DESCENDANT_DEPTH)?;
    let m = de_proto_momentum(Some(&pb))?;
    Ok(MomentumHeader {
        hash: m.hash,
        previous_hash: m.previous_hash,
        height: m.height,
        timestamp_unix: m.timestamp_unix,
    })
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
        s.serialize_field("data", &B64Bytes(&self.data))?;
        s.serialize_field("content", &self.content)?;
        s.serialize_field("changesHash", &self.changes_hash)?;
        s.serialize_field("publicKey", &NullableB64Bytes(&self.public_key))?;
        s.serialize_field("signature", &NullableB64Bytes(&self.signature))?;
        s.serialize_field("nextFusionPrice", &self.next_fusion_price)?;
        s.serialize_field("nextWorkPrice", &self.next_work_price)?;
        s.end()
    }
}

impl GoMapTarget for Momentum {
    const EXPECTING: &'static str = "a Momentum JSON object or null";
    fn on_null(&mut self) {
        *self = Momentum::default();
    }
    fn on_field<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        match match_go_field(key, MOM_JSON_FIELDS) {
            Some(0) => merge_opt(map, &mut self.version),
            Some(1) => merge_opt(map, &mut self.chain_identifier),
            Some(2) => merge_opt(map, &mut self.hash),
            Some(3) => merge_opt(map, &mut self.previous_hash),
            Some(4) => merge_opt(map, &mut self.height),
            Some(5) => merge_opt(map, &mut self.timestamp_unix),
            Some(6) => map.next_value_seed(MergeGoJsonBytes(&mut self.data)),
            Some(7) => {
                self.content = map.next_value::<MomentumContent>()?;
                Ok(())
            }
            Some(8) => merge_opt(map, &mut self.changes_hash),
            Some(9) => map.next_value_seed(MergeGoJsonBytes(&mut self.public_key)),
            Some(10) => map.next_value_seed(MergeGoJsonBytes(&mut self.signature)),
            Some(11) => merge_opt(map, &mut self.next_fusion_price),
            Some(12) => merge_opt(map, &mut self.next_work_price),
            _ => {
                let _ = map.next_value::<IgnoredAny>()?;
                Ok(())
            }
        }
    }
}

impl<'de> Deserialize<'de> for Momentum {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut m = Momentum::default();
        GoMergeMap(&mut m).deserialize(deserializer)?;
        Ok(m)
    }
}

/// Pairs a [`Momentum`] with the [`Patch`] of momentum-store changes its insertion produces.
#[derive(Clone, Debug)]
pub struct MomentumTransaction {
    pub momentum: Momentum,
    pub changes: Option<Patch>,
    /// The account-blocks of a momentum that this node did not make (`MomentumTransaction.Detailed`).
    /// They can't always be read back from the store: a send in a contract receive can take the
    /// height of another block while the rules for contract receives don't hold.
    pub account_blocks: Option<Vec<AccountBlock>>,
}

impl MomentumTransaction {
    pub fn new(momentum: Momentum, changes: Patch) -> Self {
        Self {
            momentum,
            changes: Some(changes),
            account_blocks: None,
        }
    }

    pub fn with_account_blocks(mut self, account_blocks: Vec<AccountBlock>) -> Self {
        self.account_blocks = Some(account_blocks);
        self
    }

    #[inline]
    pub const fn momentum(&self) -> &Momentum {
        &self.momentum
    }

    pub fn steal_changes(&mut self) -> Patch {
        self.changes.take().unwrap_or_default()
    }
}

/// Pairs a [`Momentum`] with the full [`AccountBlock`]s it confirms (`nom.DetailedMomentum`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetailedMomentum {
    pub momentum: Momentum,
    pub account_blocks: Vec<AccountBlock>,
}

impl DetailedMomentum {
    pub fn new(momentum: Momentum, account_blocks: Vec<AccountBlock>) -> Self {
        Self {
            momentum,
            account_blocks,
        }
    }
    pub fn marshal_json(&self) -> Result<Vec<u8>, NomError> {
        serialize_detailed_momentum_json(self)
    }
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

impl GoMapTarget for DetailedMomentum {
    const EXPECTING: &'static str = "a DetailedMomentum JSON object or null";
    fn on_field<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        if go_json_key_eq(key, "momentum") {
            map.next_value_seed(GoMergeMap(&mut self.momentum))
        } else if go_json_key_eq(key, "accountBlocks") {
            self.account_blocks = map
                .next_value::<Option<Vec<AccountBlock>>>()?
                .unwrap_or_default();
            Ok(())
        } else {
            let _ = map.next_value::<IgnoredAny>()?;
            Ok(())
        }
    }
}

impl<'de> Deserialize<'de> for DetailedMomentum {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut dm = DetailedMomentum::default();
        GoMergeMap(&mut dm).deserialize(deserializer)?;
        Ok(dm)
    }
}
