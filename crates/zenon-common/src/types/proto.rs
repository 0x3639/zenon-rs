//! Protobuf v3 wire definitions matching `common/types/protobuf.proto` tag-for-tag.
//!
//! Implemented directly over [`crate::protowire`] with zero external codegen or proc-macro crates.

#![forbid(unsafe_code)]

use crate::protowire::{
    decode_bytes, decode_tag, decode_varint, encode_bytes_field, encode_message_field,
    encode_u64_field, skip_field_iterative, ProtoError, WireType,
};

/// Mirrors `message AddressProto { bytes address = 1; }`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct AddressProto {
    pub address: Vec<u8>,
}

impl AddressProto {
    /// Encodes this message to canonical Protobuf v3 wire bytes.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.address.len() + 2);
        encode_bytes_field(1, &self.address, &mut out);
        out
    }

    /// Decodes an `AddressProto` from Protobuf v3 wire bytes.
    pub fn decode(data: &[u8]) -> Result<Self, ProtoError> {
        let mut out = Self::default();
        out.merge_from(data)?;
        Ok(out)
    }

    /// Merges Protobuf v3 wire bytes into `self` (standard protobuf submessage merge semantics).
    pub fn merge_from(&mut self, mut src: &[u8]) -> Result<(), ProtoError> {
        while !src.is_empty() {
            let (field_num, wire_type) = decode_tag(&mut src)?;
            match (field_num, wire_type) {
                (1, WireType::Bytes) => {
                    self.address = decode_bytes(&mut src)?.to_vec();
                }
                (_, wt) => skip_field_iterative(wt, field_num, &mut src)?,
            }
        }
        Ok(())
    }
}

/// Mirrors `message HashProto { bytes hash = 1; }`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct HashProto {
    pub hash: Vec<u8>,
}

impl HashProto {
    /// Encodes this message to canonical Protobuf v3 wire bytes.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.hash.len() + 2);
        encode_bytes_field(1, &self.hash, &mut out);
        out
    }

    /// Decodes a `HashProto` from Protobuf v3 wire bytes.
    pub fn decode(data: &[u8]) -> Result<Self, ProtoError> {
        let mut out = Self::default();
        out.merge_from(data)?;
        Ok(out)
    }

    /// Merges Protobuf v3 wire bytes into `self`.
    pub fn merge_from(&mut self, mut src: &[u8]) -> Result<(), ProtoError> {
        while !src.is_empty() {
            let (field_num, wire_type) = decode_tag(&mut src)?;
            match (field_num, wire_type) {
                (1, WireType::Bytes) => {
                    self.hash = decode_bytes(&mut src)?.to_vec();
                }
                (_, wt) => skip_field_iterative(wt, field_num, &mut src)?,
            }
        }
        Ok(())
    }
}

/// Mirrors `message HashHeightProto { HashProto hash = 1; uint64 height = 2; }`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct HashHeightProto {
    pub hash: Option<HashProto>,
    pub height: u64,
}

impl HashHeightProto {
    /// Encodes this message to canonical Protobuf v3 wire bytes.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(48);
        if let Some(ref h) = self.hash {
            let encoded = h.encode_to_vec();
            encode_message_field(1, &encoded, &mut out);
        }
        encode_u64_field(2, self.height, &mut out);
        out
    }

    /// Decodes a `HashHeightProto` from Protobuf v3 wire bytes.
    pub fn decode(data: &[u8]) -> Result<Self, ProtoError> {
        let mut out = Self::default();
        out.merge_from(data)?;
        Ok(out)
    }

    /// Merges Protobuf v3 wire bytes into `self`.
    pub fn merge_from(&mut self, mut src: &[u8]) -> Result<(), ProtoError> {
        while !src.is_empty() {
            let (field_num, wire_type) = decode_tag(&mut src)?;
            match (field_num, wire_type) {
                (1, WireType::Bytes) => {
                    let sub = decode_bytes(&mut src)?;
                    self.hash
                        .get_or_insert_with(HashProto::default)
                        .merge_from(sub)?;
                }
                (2, WireType::Varint) => {
                    self.height = decode_varint(&mut src)?;
                }
                (_, wt) => skip_field_iterative(wt, field_num, &mut src)?,
            }
        }
        Ok(())
    }
}

/// Mirrors `message AccountHeaderProto { AddressProto address = 1; HashHeightProto hashHeight = 2; }`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct AccountHeaderProto {
    pub address: Option<AddressProto>,
    pub hash_height: Option<HashHeightProto>,
}

impl AccountHeaderProto {
    /// Encodes this message to canonical Protobuf v3 wire bytes.
    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(72);
        if let Some(ref a) = self.address {
            let encoded = a.encode_to_vec();
            encode_message_field(1, &encoded, &mut out);
        }
        if let Some(ref hh) = self.hash_height {
            let encoded = hh.encode_to_vec();
            encode_message_field(2, &encoded, &mut out);
        }
        out
    }

    /// Decodes an `AccountHeaderProto` from Protobuf v3 wire bytes.
    pub fn decode(data: &[u8]) -> Result<Self, ProtoError> {
        let mut out = Self::default();
        out.merge_from(data)?;
        Ok(out)
    }

    /// Merges Protobuf v3 wire bytes into `self`.
    pub fn merge_from(&mut self, mut src: &[u8]) -> Result<(), ProtoError> {
        while !src.is_empty() {
            let (field_num, wire_type) = decode_tag(&mut src)?;
            match (field_num, wire_type) {
                (1, WireType::Bytes) => {
                    let sub = decode_bytes(&mut src)?;
                    self.address
                        .get_or_insert_with(AddressProto::default)
                        .merge_from(sub)?;
                }
                (2, WireType::Bytes) => {
                    let sub = decode_bytes(&mut src)?;
                    self.hash_height
                        .get_or_insert_with(HashHeightProto::default)
                        .merge_from(sub)?;
                }
                (_, wt) => skip_field_iterative(wt, field_num, &mut src)?,
            }
        }
        Ok(())
    }
}
