//! Protobuf wire schemas for `consensus/storage` (`point.proto` and `election_data.proto`).
//!
//! Field tags and wire types match `go-zenon/dev` byte-for-byte (`PORTING.md` §2.1).
//! Decoding uses Go-compatible [`ConsensusPointProto::decode_go`] and
//! [`ElectionDataProto::decode_go`], which skip known fields arriving with a mismatched wire
//! type (treating them as unknown fields, matching `google.golang.org/protobuf` and
//! `zenon-nom/src/proto.rs`).

use bytes::Buf;
use prost::encoding::{
    bytes as prost_bytes, decode_key, decode_varint, fixed32 as prost_fixed32,
    string as prost_string, DecodeContext, WireType,
};
use prost::DecodeError;

/// Maximum unknown-group nesting depth matching Go `protowire.DefaultRecursionLimit`.
const MAX_SKIP_GROUP_DEPTH: usize = 10_000;

/// Mirrors `storage.ProducerDetailProto` from `consensus/storage/point.proto`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ProducerDetailProto {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(fixed32, tag = "2")]
    pub factual_num: u32,
    #[prost(fixed32, tag = "3")]
    pub expected_num: u32,
    #[prost(bytes = "vec", tag = "4")]
    pub weight: Vec<u8>,
}

/// Mirrors `storage.ConsensusPointProto` from `consensus/storage/point.proto`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ConsensusPointProto {
    #[prost(bytes = "vec", tag = "1")]
    pub prev_hash: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub end_hash: Vec<u8>,
    #[prost(bytes = "vec", tag = "3")]
    pub total_weight: Vec<u8>,
    #[prost(message, repeated, tag = "4")]
    pub content: Vec<ProducerDetailProto>,
}

/// Mirrors `storage.PillarDelegationProto` from `consensus/storage/election_data.proto`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct PillarDelegationProto {
    #[prost(bytes = "vec", tag = "1")]
    pub producing_address: Vec<u8>,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(bytes = "vec", tag = "3")]
    pub weight: Vec<u8>,
}

/// Mirrors `storage.ElectionDataProto` from `consensus/storage/election_data.proto`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ElectionDataProto {
    #[prost(bytes = "vec", repeated, tag = "1")]
    pub producers: Vec<Vec<u8>>,
    #[prost(message, repeated, tag = "2")]
    pub delegations: Vec<PillarDelegationProto>,
}

#[inline]
fn decode_group_key(buf: &mut impl Buf) -> Result<(u32, WireType), DecodeError> {
    let key = decode_varint(buf)?;
    let field_number = key >> 3;
    if field_number == 0 || field_number > i32::MAX as u64 {
        return Err(DecodeError::new(format!("invalid key value: {key}")));
    }
    let wire_type = WireType::try_from(key & 0x07)?;
    Ok((field_number as u32, wire_type))
}

/// Skips an unknown (or mismatched-wire-type) Protobuf field iteratively without recursion,
/// matching Go `google.golang.org/protobuf` (`protowire.ConsumeFieldValue`).
fn skip_field_iterative(
    mut wire_type: WireType,
    mut tag: u32,
    buf: &mut impl Buf,
) -> Result<(), DecodeError> {
    let mut group_stack: Vec<u32> = Vec::new();
    loop {
        match wire_type {
            WireType::Varint => {
                let _ = decode_varint(buf)?;
            }
            WireType::ThirtyTwoBit => {
                if buf.remaining() < 4 {
                    return Err(DecodeError::new("buffer underflow"));
                }
                buf.advance(4);
            }
            WireType::SixtyFourBit => {
                if buf.remaining() < 8 {
                    return Err(DecodeError::new("buffer underflow"));
                }
                buf.advance(8);
            }
            WireType::LengthDelimited => {
                let len = decode_varint(buf)?;
                if len > buf.remaining() as u64 {
                    return Err(DecodeError::new("buffer underflow"));
                }
                buf.advance(len as usize);
            }
            WireType::StartGroup => {
                if group_stack.len() > MAX_SKIP_GROUP_DEPTH {
                    return Err(DecodeError::new("cannot parse invalid wire-format data"));
                }
                group_stack.push(tag);
            }
            WireType::EndGroup => {
                if group_stack.pop() != Some(tag) {
                    return Err(DecodeError::new("unexpected end group tag"));
                }
            }
        }
        if group_stack.is_empty() {
            return Ok(());
        }
        let (next_tag, next_wire_type) = decode_group_key(buf)?;
        tag = next_tag;
        wire_type = next_wire_type;
    }
}

fn decode_producer_detail_proto(buf: &mut impl Buf) -> Result<ProducerDetailProto, DecodeError> {
    let len = decode_varint(buf)?;
    if len > buf.remaining() as u64 {
        return Err(DecodeError::new("buffer underflow"));
    }
    let mut limited = buf.take(len as usize);
    let mut detail = ProducerDetailProto::default();
    let ctx = DecodeContext::default();
    while limited.has_remaining() {
        let (tag, wire_type) = decode_key(&mut limited)?;
        match (tag, wire_type) {
            (1, WireType::LengthDelimited) => {
                prost_string::merge(wire_type, &mut detail.name, &mut limited, ctx.clone())?;
            }
            (2, WireType::ThirtyTwoBit) => {
                prost_fixed32::merge(
                    wire_type,
                    &mut detail.factual_num,
                    &mut limited,
                    ctx.clone(),
                )?;
            }
            (3, WireType::ThirtyTwoBit) => {
                prost_fixed32::merge(
                    wire_type,
                    &mut detail.expected_num,
                    &mut limited,
                    ctx.clone(),
                )?;
            }
            (4, WireType::LengthDelimited) => {
                prost_bytes::merge(wire_type, &mut detail.weight, &mut limited, ctx.clone())?;
            }
            _ => {
                skip_field_iterative(wire_type, tag, &mut limited)?;
            }
        }
    }
    Ok(detail)
}

fn decode_pillar_delegation_proto(
    buf: &mut impl Buf,
) -> Result<PillarDelegationProto, DecodeError> {
    let len = decode_varint(buf)?;
    if len > buf.remaining() as u64 {
        return Err(DecodeError::new("buffer underflow"));
    }
    let mut limited = buf.take(len as usize);
    let mut del = PillarDelegationProto::default();
    let ctx = DecodeContext::default();
    while limited.has_remaining() {
        let (tag, wire_type) = decode_key(&mut limited)?;
        match (tag, wire_type) {
            (1, WireType::LengthDelimited) => {
                prost_bytes::merge(
                    wire_type,
                    &mut del.producing_address,
                    &mut limited,
                    ctx.clone(),
                )?;
            }
            (2, WireType::LengthDelimited) => {
                prost_string::merge(wire_type, &mut del.name, &mut limited, ctx.clone())?;
            }
            (3, WireType::LengthDelimited) => {
                prost_bytes::merge(wire_type, &mut del.weight, &mut limited, ctx.clone())?;
            }
            _ => {
                skip_field_iterative(wire_type, tag, &mut limited)?;
            }
        }
    }
    Ok(del)
}

impl ConsensusPointProto {
    /// Decodes wire bytes with Go `google.golang.org/protobuf` semantics, skipping known tags
    /// that arrive with mismatched wire types rather than rejecting them.
    pub fn decode_go(mut buf: &[u8]) -> Result<Self, DecodeError> {
        let mut pb = Self::default();
        let ctx = DecodeContext::default();
        while buf.has_remaining() {
            let (tag, wire_type) = decode_key(&mut buf)?;
            match (tag, wire_type) {
                (1, WireType::LengthDelimited) => {
                    prost_bytes::merge(wire_type, &mut pb.prev_hash, &mut buf, ctx.clone())?;
                }
                (2, WireType::LengthDelimited) => {
                    prost_bytes::merge(wire_type, &mut pb.end_hash, &mut buf, ctx.clone())?;
                }
                (3, WireType::LengthDelimited) => {
                    prost_bytes::merge(wire_type, &mut pb.total_weight, &mut buf, ctx.clone())?;
                }
                (4, WireType::LengthDelimited) => {
                    pb.content.push(decode_producer_detail_proto(&mut buf)?);
                }
                _ => {
                    skip_field_iterative(wire_type, tag, &mut buf)?;
                }
            }
        }
        Ok(pb)
    }
}

impl ElectionDataProto {
    /// Decodes wire bytes with Go `google.golang.org/protobuf` semantics, skipping known tags
    /// that arrive with mismatched wire types rather than rejecting them.
    pub fn decode_go(mut buf: &[u8]) -> Result<Self, DecodeError> {
        let mut pb = Self::default();
        let ctx = DecodeContext::default();
        while buf.has_remaining() {
            let (tag, wire_type) = decode_key(&mut buf)?;
            match (tag, wire_type) {
                (1, WireType::LengthDelimited) => {
                    let mut entry = Vec::new();
                    prost_bytes::merge(wire_type, &mut entry, &mut buf, ctx.clone())?;
                    pb.producers.push(entry);
                }
                (2, WireType::LengthDelimited) => {
                    pb.delegations
                        .push(decode_pillar_delegation_proto(&mut buf)?);
                }
                _ => {
                    skip_field_iterative(wire_type, tag, &mut buf)?;
                }
            }
        }
        Ok(pb)
    }
}
