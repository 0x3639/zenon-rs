//! Protobuf wire definitions matching `chain/nom/protobuf.proto` tag-for-tag.
//!
//! Tag 16 in [`AccountBlockProto`] is intentionally skipped to match Go's wire schema.
//!
//! [`AccountBlockProto`] implements iterative (O(1) Rust call stack) [`Drop`], [`Clone`],
//! [`PartialEq`], [`fmt::Debug`], and [`prost::Message`] (`encoded_len`, `encode_raw`,
//! `merge`, `merge_field`, `clear`) so descendant trees up to [`MAX_DESCENDANT_DEPTH`]
//! (`10_000`) encode, decode, clone, compare, format, and drop safely on a 2 MiB stack.

use std::fmt;
use std::ops::Range;

use bytes::{Buf, BufMut};
use prost::encoding::{
    bytes as prost_bytes, decode_key, decode_varint, encode_varint, encoded_len_varint,
    message as prost_message, uint64 as prost_uint64, DecodeContext, WireType,
};
use prost::{DecodeError, Message};
use zenon_common::types::{AccountHeaderProto, AddressProto, HashHeightProto, HashProto};

use crate::account_block::MAX_DESCENDANT_DEPTH;
use crate::error::NomError;

/// Tag 13, wire type 2 (length-delimited): `(13 << 3) | 2 = 0x6a`.
const DESCENDANT_BLOCKS_TAG_BYTE: u8 = (13 << 3) | 2;

/// Mirrors `message AccountBlockProto` from `chain/nom/protobuf.proto`.
///
/// Field tags are identical to Go (`1..=15`, skipping `16`, `17..=23`).
#[derive(Default)]
pub struct AccountBlockProto {
    pub version: u64,
    pub chain_identifier: u64,
    pub block_type: u64,
    pub hash: Option<HashProto>,
    pub previous_hash: Option<HashProto>,
    pub height: u64,
    pub momentum_acknowledged: Option<HashHeightProto>,
    pub address: Option<AddressProto>,
    pub to_address: Option<AddressProto>,
    pub amount: Vec<u8>,
    pub token_standard: Vec<u8>,
    pub from_block_hash: Option<HashProto>,
    pub descendant_blocks: Vec<AccountBlockProto>,
    pub data: Vec<u8>,
    pub fused_plasma: u64,
    // Tag 16 is intentionally skipped in Go's chain/nom/protobuf.proto.
    pub difficulty: u64,
    pub nonce: Vec<u8>,
    pub base_plasma: u64,
    pub total_plasma: u64,
    pub changes_hash: Option<HashProto>,
    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,
}

impl AccountBlockProto {
    /// Decodes Protobuf wire bytes iteratively into an [`AccountBlockProto`], enforcing
    /// `max_depth` on nested `descendant_blocks` (and unknown Protobuf groups) without
    /// recursion.
    ///
    /// Maps nesting overflow to [`NomError::ProtobufRecursionDepth`] and wire syntax errors
    /// to [`NomError::ProtobufDecode`].
    pub fn decode_iterative(mut data: &[u8], max_depth: usize) -> Result<Self, NomError> {
        let mut pb = Self::default();
        merge_account_block_proto(&mut pb, &mut data, max_depth).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("recursion") {
                NomError::ProtobufRecursionDepth(msg)
            } else {
                NomError::ProtobufDecode(msg)
            }
        })?;
        Ok(pb)
    }
}

impl Drop for AccountBlockProto {
    fn drop(&mut self) {
        let mut stack = std::mem::take(&mut self.descendant_blocks);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.descendant_blocks);
        }
    }
}

impl Clone for AccountBlockProto {
    fn clone(&self) -> Self {
        fn shallow_clone(src: &AccountBlockProto) -> AccountBlockProto {
            AccountBlockProto {
                version: src.version,
                chain_identifier: src.chain_identifier,
                block_type: src.block_type,
                hash: src.hash.clone(),
                previous_hash: src.previous_hash.clone(),
                height: src.height,
                momentum_acknowledged: src.momentum_acknowledged.clone(),
                address: src.address.clone(),
                to_address: src.to_address.clone(),
                amount: src.amount.clone(),
                token_standard: src.token_standard.clone(),
                from_block_hash: src.from_block_hash.clone(),
                descendant_blocks: Vec::with_capacity(src.descendant_blocks.len()),
                data: src.data.clone(),
                fused_plasma: src.fused_plasma,
                difficulty: src.difficulty,
                nonce: src.nonce.clone(),
                base_plasma: src.base_plasma,
                total_plasma: src.total_plasma,
                changes_hash: src.changes_hash.clone(),
                public_key: src.public_key.clone(),
                signature: src.signature.clone(),
            }
        }

        struct CloneFrame<'a> {
            src: &'a AccountBlockProto,
            dst: AccountBlockProto,
            next_child: usize,
        }

        let mut stack = vec![CloneFrame {
            src: self,
            dst: shallow_clone(self),
            next_child: 0,
        }];

        loop {
            let top = stack.last_mut().unwrap();
            if top.next_child < top.src.descendant_blocks.len() {
                let child = &top.src.descendant_blocks[top.next_child];
                top.next_child += 1;
                stack.push(CloneFrame {
                    src: child,
                    dst: shallow_clone(child),
                    next_child: 0,
                });
            } else {
                let finished = stack.pop().unwrap().dst;
                if let Some(parent) = stack.last_mut() {
                    parent.dst.descendant_blocks.push(finished);
                } else {
                    return finished;
                }
            }
        }
    }
}

impl PartialEq for AccountBlockProto {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((a, b)) = stack.pop() {
            let scalars_eq = a.version == b.version
                && a.chain_identifier == b.chain_identifier
                && a.block_type == b.block_type
                && a.hash == b.hash
                && a.previous_hash == b.previous_hash
                && a.height == b.height
                && a.momentum_acknowledged == b.momentum_acknowledged
                && a.address == b.address
                && a.to_address == b.to_address
                && a.amount == b.amount
                && a.token_standard == b.token_standard
                && a.from_block_hash == b.from_block_hash
                && a.data == b.data
                && a.fused_plasma == b.fused_plasma
                && a.difficulty == b.difficulty
                && a.nonce == b.nonce
                && a.base_plasma == b.base_plasma
                && a.total_plasma == b.total_plasma
                && a.changes_hash == b.changes_hash
                && a.public_key == b.public_key
                && a.signature == b.signature
                && a.descendant_blocks.len() == b.descendant_blocks.len();
            if !scalars_eq {
                return false;
            }
            for (ca, cb) in a.descendant_blocks.iter().zip(b.descendant_blocks.iter()) {
                stack.push((ca, cb));
            }
        }
        true
    }
}

impl Eq for AccountBlockProto {}

impl fmt::Debug for AccountBlockProto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        enum Step<'a> {
            Proto(&'a AccountBlockProto),
            Comma,
            Tail(&'a AccountBlockProto),
        }

        let mut stack = vec![Step::Proto(self)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Comma => f.write_str(", ")?,
                Step::Proto(pb) => {
                    write!(
                        f,
                        "AccountBlockProto {{ version: {:?}, chain_identifier: {:?}, block_type: {:?}, hash: {:?}, previous_hash: {:?}, height: {:?}, momentum_acknowledged: {:?}, address: {:?}, to_address: {:?}, amount: {:?}, token_standard: {:?}, from_block_hash: {:?}, descendant_blocks: [",
                        pb.version,
                        pb.chain_identifier,
                        pb.block_type,
                        pb.hash,
                        pb.previous_hash,
                        pb.height,
                        pb.momentum_acknowledged,
                        pb.address,
                        pb.to_address,
                        pb.amount,
                        pb.token_standard,
                        pb.from_block_hash,
                    )?;
                    stack.push(Step::Tail(pb));
                    for (i, child) in pb.descendant_blocks.iter().enumerate().rev() {
                        stack.push(Step::Proto(child));
                        if i > 0 {
                            stack.push(Step::Comma);
                        }
                    }
                }
                Step::Tail(pb) => {
                    write!(
                        f,
                        "], data: {:?}, fused_plasma: {:?}, difficulty: {:?}, nonce: {:?}, base_plasma: {:?}, total_plasma: {:?}, changes_hash: {:?}, public_key: {:?}, signature: {:?} }}",
                        pb.data,
                        pb.fused_plasma,
                        pb.difficulty,
                        pb.nonce,
                        pb.base_plasma,
                        pb.total_plasma,
                        pb.changes_hash,
                        pb.public_key,
                        pb.signature,
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn encoded_len_prefix(pb: &AccountBlockProto) -> usize {
    let mut len = 0;
    if pb.version != 0 {
        len += prost_uint64::encoded_len(1, &pb.version);
    }
    if pb.chain_identifier != 0 {
        len += prost_uint64::encoded_len(2, &pb.chain_identifier);
    }
    if pb.block_type != 0 {
        len += prost_uint64::encoded_len(3, &pb.block_type);
    }
    if let Some(ref m) = pb.hash {
        len += prost_message::encoded_len(4, m);
    }
    if let Some(ref m) = pb.previous_hash {
        len += prost_message::encoded_len(5, m);
    }
    if pb.height != 0 {
        len += prost_uint64::encoded_len(6, &pb.height);
    }
    if let Some(ref m) = pb.momentum_acknowledged {
        len += prost_message::encoded_len(7, m);
    }
    if let Some(ref m) = pb.address {
        len += prost_message::encoded_len(8, m);
    }
    if let Some(ref m) = pb.to_address {
        len += prost_message::encoded_len(9, m);
    }
    if !pb.amount.is_empty() {
        len += prost_bytes::encoded_len(10, &pb.amount);
    }
    if !pb.token_standard.is_empty() {
        len += prost_bytes::encoded_len(11, &pb.token_standard);
    }
    if let Some(ref m) = pb.from_block_hash {
        len += prost_message::encoded_len(12, m);
    }
    len
}

fn encoded_len_suffix(pb: &AccountBlockProto) -> usize {
    let mut len = 0;
    if !pb.data.is_empty() {
        len += prost_bytes::encoded_len(14, &pb.data);
    }
    if pb.fused_plasma != 0 {
        len += prost_uint64::encoded_len(15, &pb.fused_plasma);
    }
    // Tag 16 intentionally skipped.
    if pb.difficulty != 0 {
        len += prost_uint64::encoded_len(17, &pb.difficulty);
    }
    if !pb.nonce.is_empty() {
        len += prost_bytes::encoded_len(18, &pb.nonce);
    }
    if pb.base_plasma != 0 {
        len += prost_uint64::encoded_len(19, &pb.base_plasma);
    }
    if pb.total_plasma != 0 {
        len += prost_uint64::encoded_len(20, &pb.total_plasma);
    }
    if let Some(ref m) = pb.changes_hash {
        len += prost_message::encoded_len(21, m);
    }
    if !pb.public_key.is_empty() {
        len += prost_bytes::encoded_len(22, &pb.public_key);
    }
    if !pb.signature.is_empty() {
        len += prost_bytes::encoded_len(23, &pb.signature);
    }
    len
}

fn encode_prefix(pb: &AccountBlockProto, buf: &mut impl BufMut) {
    if pb.version != 0 {
        prost_uint64::encode(1, &pb.version, buf);
    }
    if pb.chain_identifier != 0 {
        prost_uint64::encode(2, &pb.chain_identifier, buf);
    }
    if pb.block_type != 0 {
        prost_uint64::encode(3, &pb.block_type, buf);
    }
    if let Some(ref m) = pb.hash {
        prost_message::encode(4, m, buf);
    }
    if let Some(ref m) = pb.previous_hash {
        prost_message::encode(5, m, buf);
    }
    if pb.height != 0 {
        prost_uint64::encode(6, &pb.height, buf);
    }
    if let Some(ref m) = pb.momentum_acknowledged {
        prost_message::encode(7, m, buf);
    }
    if let Some(ref m) = pb.address {
        prost_message::encode(8, m, buf);
    }
    if let Some(ref m) = pb.to_address {
        prost_message::encode(9, m, buf);
    }
    if !pb.amount.is_empty() {
        prost_bytes::encode(10, &pb.amount, buf);
    }
    if !pb.token_standard.is_empty() {
        prost_bytes::encode(11, &pb.token_standard, buf);
    }
    if let Some(ref m) = pb.from_block_hash {
        prost_message::encode(12, m, buf);
    }
}

fn encode_suffix(pb: &AccountBlockProto, buf: &mut impl BufMut) {
    if !pb.data.is_empty() {
        prost_bytes::encode(14, &pb.data, buf);
    }
    if pb.fused_plasma != 0 {
        prost_uint64::encode(15, &pb.fused_plasma, buf);
    }
    // Tag 16 intentionally skipped.
    if pb.difficulty != 0 {
        prost_uint64::encode(17, &pb.difficulty, buf);
    }
    if !pb.nonce.is_empty() {
        prost_bytes::encode(18, &pb.nonce, buf);
    }
    if pb.base_plasma != 0 {
        prost_uint64::encode(19, &pb.base_plasma, buf);
    }
    if pb.total_plasma != 0 {
        prost_uint64::encode(20, &pb.total_plasma, buf);
    }
    if let Some(ref m) = pb.changes_hash {
        prost_message::encode(21, m, buf);
    }
    if !pb.public_key.is_empty() {
        prost_bytes::encode(22, &pb.public_key, buf);
    }
    if !pb.signature.is_empty() {
        prost_bytes::encode(23, &pb.signature, buf);
    }
}

fn flatten_proto_tree_and_sizes(
    root: &AccountBlockProto,
) -> (Vec<&AccountBlockProto>, Vec<Range<usize>>, Vec<usize>) {
    let mut nodes: Vec<&AccountBlockProto> = vec![root];
    let mut child_ranges: Vec<Range<usize>> = Vec::new();
    let mut i = 0;
    while i < nodes.len() {
        let node = nodes[i];
        let start = nodes.len();
        for child in &node.descendant_blocks {
            nodes.push(child);
        }
        child_ranges.push(start..nodes.len());
        i += 1;
    }

    let mut total_lens = vec![0usize; nodes.len()];
    for idx in (0..nodes.len()).rev() {
        let mut len = encoded_len_prefix(nodes[idx]) + encoded_len_suffix(nodes[idx]);
        for c in child_ranges[idx].clone() {
            let child_len = total_lens[c];
            len += 1 + encoded_len_varint(child_len as u64) + child_len;
        }
        total_lens[idx] = len;
    }

    (nodes, child_ranges, total_lens)
}

/// Decodes a Protobuf tag inside a skipped unknown group, matching Go `protowire.ConsumeTag`
/// which accepts field numbers `1..=i32::MAX` (`2^31 - 1`), wider than top-level message
/// decoding (`1..=2^29 - 1`).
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

/// Skips an unknown (or mismatched-wire-type) Protobuf field iteratively, matching Go
/// `protowire.ConsumeFieldValue` (`consumeFieldValueD` starts with a fresh
/// `protowire.DefaultRecursionLimit = 10_000` group-nesting countdown independent of the
/// outer message-frame budget, accepts up to `10_001` nested `StartGroup`s, and surfaces
/// `10_002+` as a generic wire decode error rather than `ProtobufRecursionDepth`).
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
                if group_stack.len() > MAX_DESCENDANT_DEPTH {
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

fn merge_hash_proto_field(
    slot: &mut Option<HashProto>,
    buf: &mut impl Buf,
    remaining_budget: usize,
) -> Result<(), DecodeError> {
    let len = decode_varint(buf)?;
    if len > buf.remaining() as u64 {
        return Err(DecodeError::new("buffer underflow"));
    }
    if remaining_budget == 0 {
        return Err(DecodeError::new("exceeded maximum recursion depth"));
    }
    let target = slot.get_or_insert_with(Default::default);
    let mut limited = buf.take(len as usize);
    let ctx = DecodeContext::default();
    while limited.has_remaining() {
        let (tag, wire_type) = decode_key(&mut limited)?;
        if tag == 1 && wire_type == WireType::LengthDelimited {
            prost_bytes::merge(wire_type, &mut target.hash, &mut limited, ctx.clone())?;
        } else {
            skip_field_iterative(wire_type, tag, &mut limited)?;
        }
    }
    Ok(())
}

fn merge_address_proto_field(
    slot: &mut Option<AddressProto>,
    buf: &mut impl Buf,
    remaining_budget: usize,
) -> Result<(), DecodeError> {
    let len = decode_varint(buf)?;
    if len > buf.remaining() as u64 {
        return Err(DecodeError::new("buffer underflow"));
    }
    if remaining_budget == 0 {
        return Err(DecodeError::new("exceeded maximum recursion depth"));
    }
    let target = slot.get_or_insert_with(Default::default);
    let mut limited = buf.take(len as usize);
    let ctx = DecodeContext::default();
    while limited.has_remaining() {
        let (tag, wire_type) = decode_key(&mut limited)?;
        if tag == 1 && wire_type == WireType::LengthDelimited {
            prost_bytes::merge(wire_type, &mut target.address, &mut limited, ctx.clone())?;
        } else {
            skip_field_iterative(wire_type, tag, &mut limited)?;
        }
    }
    Ok(())
}

fn merge_hash_height_proto_field(
    slot: &mut Option<HashHeightProto>,
    buf: &mut impl Buf,
    remaining_budget: usize,
) -> Result<(), DecodeError> {
    let len = decode_varint(buf)?;
    if len > buf.remaining() as u64 {
        return Err(DecodeError::new("buffer underflow"));
    }
    if remaining_budget == 0 {
        return Err(DecodeError::new("exceeded maximum recursion depth"));
    }
    let sub_budget = remaining_budget - 1;
    let target = slot.get_or_insert_with(Default::default);
    let mut limited = buf.take(len as usize);
    let ctx = DecodeContext::default();
    while limited.has_remaining() {
        let (tag, wire_type) = decode_key(&mut limited)?;
        match (tag, wire_type) {
            (1, WireType::LengthDelimited) => {
                merge_hash_proto_field(&mut target.hash, &mut limited, sub_budget)?;
            }
            (2, WireType::Varint) => {
                prost_uint64::merge(wire_type, &mut target.height, &mut limited, ctx.clone())?;
            }
            _ => {
                skip_field_iterative(wire_type, tag, &mut limited)?;
            }
        }
    }
    Ok(())
}

fn merge_account_header_proto_field(
    out: &mut Vec<AccountHeaderProto>,
    buf: &mut impl Buf,
    remaining_budget: usize,
) -> Result<(), DecodeError> {
    let len = decode_varint(buf)?;
    if len > buf.remaining() as u64 {
        return Err(DecodeError::new("buffer underflow"));
    }
    if remaining_budget == 0 {
        return Err(DecodeError::new("exceeded maximum recursion depth"));
    }
    let sub_budget = remaining_budget - 1;
    let mut header = AccountHeaderProto::default();
    let mut limited = buf.take(len as usize);
    while limited.has_remaining() {
        let (tag, wire_type) = decode_key(&mut limited)?;
        match (tag, wire_type) {
            (1, WireType::LengthDelimited) => {
                merge_address_proto_field(&mut header.address, &mut limited, sub_budget)?;
            }
            (2, WireType::LengthDelimited) => {
                merge_hash_height_proto_field(&mut header.hash_height, &mut limited, sub_budget)?;
            }
            _ => {
                skip_field_iterative(wire_type, tag, &mut limited)?;
            }
        }
    }
    out.push(header);
    Ok(())
}

fn merge_non_descendant_field(
    pb: &mut AccountBlockProto,
    tag: u32,
    wire_type: WireType,
    buf: &mut impl Buf,
    remaining_budget: usize,
) -> Result<(), DecodeError> {
    let ctx = DecodeContext::default();
    // Match Go `google.golang.org/protobuf`: a known tag with a mismatched wire type is
    // skipped as an unknown field rather than returning a decode error.
    match (tag, wire_type) {
        (1, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.version, buf, ctx),
        (2, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.chain_identifier, buf, ctx),
        (3, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.block_type, buf, ctx),
        (4, WireType::LengthDelimited) => {
            merge_hash_proto_field(&mut pb.hash, buf, remaining_budget)
        }
        (5, WireType::LengthDelimited) => {
            merge_hash_proto_field(&mut pb.previous_hash, buf, remaining_budget)
        }
        (6, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.height, buf, ctx),
        (7, WireType::LengthDelimited) => {
            merge_hash_height_proto_field(&mut pb.momentum_acknowledged, buf, remaining_budget)
        }
        (8, WireType::LengthDelimited) => {
            merge_address_proto_field(&mut pb.address, buf, remaining_budget)
        }
        (9, WireType::LengthDelimited) => {
            merge_address_proto_field(&mut pb.to_address, buf, remaining_budget)
        }
        (10, WireType::LengthDelimited) => prost_bytes::merge(wire_type, &mut pb.amount, buf, ctx),
        (11, WireType::LengthDelimited) => {
            prost_bytes::merge(wire_type, &mut pb.token_standard, buf, ctx)
        }
        (12, WireType::LengthDelimited) => {
            merge_hash_proto_field(&mut pb.from_block_hash, buf, remaining_budget)
        }
        (14, WireType::LengthDelimited) => prost_bytes::merge(wire_type, &mut pb.data, buf, ctx),
        (15, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.fused_plasma, buf, ctx),
        // Tag 16 intentionally skipped; handled as unknown field below.
        (17, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.difficulty, buf, ctx),
        (18, WireType::LengthDelimited) => prost_bytes::merge(wire_type, &mut pb.nonce, buf, ctx),
        (19, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.base_plasma, buf, ctx),
        (20, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.total_plasma, buf, ctx),
        (21, WireType::LengthDelimited) => {
            merge_hash_proto_field(&mut pb.changes_hash, buf, remaining_budget)
        }
        (22, WireType::LengthDelimited) => {
            prost_bytes::merge(wire_type, &mut pb.public_key, buf, ctx)
        }
        (23, WireType::LengthDelimited) => {
            prost_bytes::merge(wire_type, &mut pb.signature, buf, ctx)
        }
        _ => skip_field_iterative(wire_type, tag, buf),
    }
}

/// Iteratively merges Protobuf wire bytes from `buf` into `target` in O(1) Rust call stack,
/// matching Go's `protowire.DefaultRecursionLimit` message-frame budget (counting every
/// nested message frame including `AccountBlockProto`, `HashHeightProto`, `HashProto`, and
/// `AddressProto`).
///
/// With `max_depth = 10_000`, populated `AccountBlock` trees decode up to descendant depth
/// `9_997` (root + `9_997` descendants + `HashHeightProto` + `HashProto` = `10_000` frames)
/// and reject depth `>= 9_998` with `"exceeded maximum recursion depth"`.
fn merge_account_block_proto(
    target: &mut AccountBlockProto,
    buf: &mut impl Buf,
    max_depth: usize,
) -> Result<(), DecodeError> {
    if max_depth == 0 {
        return Err(DecodeError::new("exceeded maximum recursion depth"));
    }

    struct DecodeFrame {
        proto: AccountBlockProto,
        /// Value of `buf.remaining()` at which this submessage ends.
        end_remaining: usize,
        /// Remaining submessage frame budget below this message (Go `opts.depth` after decrement).
        remaining_budget: usize,
    }

    let mut stack = vec![DecodeFrame {
        proto: std::mem::take(target),
        end_remaining: 0,
        remaining_budget: max_depth - 1,
    }];

    loop {
        let remaining = buf.remaining();
        let (end_remaining, remaining_budget) = {
            let top = stack.last().unwrap();
            (top.end_remaining, top.remaining_budget)
        };
        if remaining == end_remaining {
            let finished = stack.pop().unwrap().proto;
            if let Some(parent) = stack.last_mut() {
                parent.proto.descendant_blocks.push(finished);
                continue;
            }
            *target = finished;
            return Ok(());
        }
        if remaining < end_remaining {
            return Err(DecodeError::new("delimited length exceeded"));
        }

        let avail = remaining - end_remaining;
        let mut limited = (&mut *buf).take(avail);
        let (tag, wire_type) = decode_key(&mut limited)?;

        if tag == 13 && wire_type == WireType::LengthDelimited {
            let len = decode_varint(&mut limited)?;
            if len > limited.remaining() as u64 {
                return Err(DecodeError::new("buffer underflow"));
            }
            let len = len as usize;
            if remaining_budget == 0 {
                return Err(DecodeError::new("exceeded maximum recursion depth"));
            }
            let child_end = buf.remaining() - len;
            stack.push(DecodeFrame {
                proto: AccountBlockProto::default(),
                end_remaining: child_end,
                remaining_budget: remaining_budget - 1,
            });
        } else {
            let proto = &mut stack.last_mut().unwrap().proto;
            merge_non_descendant_field(proto, tag, wire_type, &mut limited, remaining_budget)?;
        }
    }
}

impl Message for AccountBlockProto {
    fn encode_raw(&self, buf: &mut impl BufMut) {
        enum WriteStep {
            Node(usize),
            ChildHeader(usize),
            Suffix(usize),
        }

        let (nodes, child_ranges, total_lens) = flatten_proto_tree_and_sizes(self);
        let mut stack = vec![WriteStep::Node(0)];
        while let Some(step) = stack.pop() {
            match step {
                WriteStep::Node(idx) => {
                    encode_prefix(nodes[idx], buf);
                    stack.push(WriteStep::Suffix(idx));
                    for c in child_ranges[idx].clone().rev() {
                        stack.push(WriteStep::Node(c));
                        stack.push(WriteStep::ChildHeader(c));
                    }
                }
                WriteStep::ChildHeader(c) => {
                    buf.put_u8(DESCENDANT_BLOCKS_TAG_BYTE);
                    encode_varint(total_lens[c] as u64, buf);
                }
                WriteStep::Suffix(idx) => {
                    encode_suffix(nodes[idx], buf);
                }
            }
        }
    }

    fn merge(&mut self, mut buf: impl Buf) -> Result<(), DecodeError> {
        merge_account_block_proto(self, &mut buf, MAX_DESCENDANT_DEPTH)
    }

    fn merge_field(
        &mut self,
        tag: u32,
        wire_type: WireType,
        buf: &mut impl Buf,
        _ctx: DecodeContext,
    ) -> Result<(), DecodeError> {
        if tag == 13 && wire_type == WireType::LengthDelimited {
            let len = decode_varint(buf)?;
            if len > buf.remaining() as u64 {
                return Err(DecodeError::new("buffer underflow"));
            }
            let mut child = AccountBlockProto::default();
            let mut limited = buf.take(len as usize);
            merge_account_block_proto(
                &mut child,
                &mut limited,
                MAX_DESCENDANT_DEPTH.saturating_sub(1),
            )?;
            self.descendant_blocks.push(child);
            Ok(())
        } else {
            merge_non_descendant_field(
                self,
                tag,
                wire_type,
                buf,
                MAX_DESCENDANT_DEPTH.saturating_sub(1),
            )
        }
    }

    fn encoded_len(&self) -> usize {
        let (_, _, total_lens) = flatten_proto_tree_and_sizes(self);
        total_lens[0]
    }

    fn clear(&mut self) {
        let mut stack = std::mem::take(&mut self.descendant_blocks);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.descendant_blocks);
        }
        *self = Self::default();
    }
}

/// Mirrors `message MomentumProto` from `chain/nom/protobuf.proto`.
///
/// Implements [`prost::Message`] with the same Go-parity iterative wire decoder as
/// [`AccountBlockProto`]: skips known tags arriving with mismatched wire types as unknown
/// fields and skips nested unknown groups iteratively up to Go's `protowire.ConsumeFieldValue`
/// limit (`10_001`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MomentumProto {
    pub version: u64,
    pub chain_identifier: u64,
    pub hash: Option<HashProto>,
    pub previous_hash: Option<HashProto>,
    pub height: u64,
    pub timestamp: u64,
    pub data: Vec<u8>,
    pub content: Vec<AccountHeaderProto>,
    pub changes_hash: Option<HashProto>,
    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,
    pub next_fusion_price: u64,
    pub next_work_price: u64,
}

impl MomentumProto {
    /// Decodes Protobuf wire bytes into a [`MomentumProto`] using the Go-parity iterative
    /// wire decoder (skipping mismatched wire types and nested unknown groups iteratively).
    pub fn decode_iterative(mut data: &[u8], max_depth: usize) -> Result<Self, NomError> {
        let mut pb = Self::default();
        merge_momentum_proto(&mut pb, &mut data, max_depth).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("recursion") {
                NomError::ProtobufRecursionDepth(msg)
            } else {
                NomError::ProtobufDecode(msg)
            }
        })?;
        Ok(pb)
    }
}

fn merge_momentum_field(
    pb: &mut MomentumProto,
    tag: u32,
    wire_type: WireType,
    buf: &mut impl Buf,
    remaining_budget: usize,
) -> Result<(), DecodeError> {
    let ctx = DecodeContext::default();
    match (tag, wire_type) {
        (1, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.version, buf, ctx),
        (2, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.chain_identifier, buf, ctx),
        (3, WireType::LengthDelimited) => {
            merge_hash_proto_field(&mut pb.hash, buf, remaining_budget)
        }
        (4, WireType::LengthDelimited) => {
            merge_hash_proto_field(&mut pb.previous_hash, buf, remaining_budget)
        }
        (5, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.height, buf, ctx),
        (6, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.timestamp, buf, ctx),
        (7, WireType::LengthDelimited) => prost_bytes::merge(wire_type, &mut pb.data, buf, ctx),
        (8, WireType::LengthDelimited) => {
            merge_account_header_proto_field(&mut pb.content, buf, remaining_budget)
        }
        (9, WireType::LengthDelimited) => {
            merge_hash_proto_field(&mut pb.changes_hash, buf, remaining_budget)
        }
        (10, WireType::LengthDelimited) => {
            prost_bytes::merge(wire_type, &mut pb.public_key, buf, ctx)
        }
        (11, WireType::LengthDelimited) => {
            prost_bytes::merge(wire_type, &mut pb.signature, buf, ctx)
        }
        (12, WireType::Varint) => {
            prost_uint64::merge(wire_type, &mut pb.next_fusion_price, buf, ctx)
        }
        (13, WireType::Varint) => prost_uint64::merge(wire_type, &mut pb.next_work_price, buf, ctx),
        _ => skip_field_iterative(wire_type, tag, buf),
    }
}

fn merge_momentum_proto(
    target: &mut MomentumProto,
    buf: &mut impl Buf,
    max_depth: usize,
) -> Result<(), DecodeError> {
    if max_depth == 0 {
        return Err(DecodeError::new("exceeded maximum recursion depth"));
    }
    let remaining_budget = max_depth - 1;
    while buf.has_remaining() {
        let (tag, wire_type) = decode_key(buf)?;
        merge_momentum_field(target, tag, wire_type, buf, remaining_budget)?;
    }
    Ok(())
}

impl Message for MomentumProto {
    fn encode_raw(&self, buf: &mut impl BufMut) {
        if self.version != 0 {
            prost_uint64::encode(1, &self.version, buf);
        }
        if self.chain_identifier != 0 {
            prost_uint64::encode(2, &self.chain_identifier, buf);
        }
        if let Some(ref m) = self.hash {
            prost_message::encode(3, m, buf);
        }
        if let Some(ref m) = self.previous_hash {
            prost_message::encode(4, m, buf);
        }
        if self.height != 0 {
            prost_uint64::encode(5, &self.height, buf);
        }
        if self.timestamp != 0 {
            prost_uint64::encode(6, &self.timestamp, buf);
        }
        if !self.data.is_empty() {
            prost_bytes::encode(7, &self.data, buf);
        }
        prost_message::encode_repeated(8, &self.content, buf);
        if let Some(ref m) = self.changes_hash {
            prost_message::encode(9, m, buf);
        }
        if !self.public_key.is_empty() {
            prost_bytes::encode(10, &self.public_key, buf);
        }
        if !self.signature.is_empty() {
            prost_bytes::encode(11, &self.signature, buf);
        }
        if self.next_fusion_price != 0 {
            prost_uint64::encode(12, &self.next_fusion_price, buf);
        }
        if self.next_work_price != 0 {
            prost_uint64::encode(13, &self.next_work_price, buf);
        }
    }

    fn merge(&mut self, mut buf: impl Buf) -> Result<(), DecodeError> {
        merge_momentum_proto(self, &mut buf, MAX_DESCENDANT_DEPTH)
    }

    fn merge_field(
        &mut self,
        tag: u32,
        wire_type: WireType,
        buf: &mut impl Buf,
        _ctx: DecodeContext,
    ) -> Result<(), DecodeError> {
        merge_momentum_field(
            self,
            tag,
            wire_type,
            buf,
            MAX_DESCENDANT_DEPTH.saturating_sub(1),
        )
    }

    fn encoded_len(&self) -> usize {
        let mut len = 0;
        if self.version != 0 {
            len += prost_uint64::encoded_len(1, &self.version);
        }
        if self.chain_identifier != 0 {
            len += prost_uint64::encoded_len(2, &self.chain_identifier);
        }
        if let Some(ref m) = self.hash {
            len += prost_message::encoded_len(3, m);
        }
        if let Some(ref m) = self.previous_hash {
            len += prost_message::encoded_len(4, m);
        }
        if self.height != 0 {
            len += prost_uint64::encoded_len(5, &self.height);
        }
        if self.timestamp != 0 {
            len += prost_uint64::encoded_len(6, &self.timestamp);
        }
        if !self.data.is_empty() {
            len += prost_bytes::encoded_len(7, &self.data);
        }
        len += prost_message::encoded_len_repeated(8, &self.content);
        if let Some(ref m) = self.changes_hash {
            len += prost_message::encoded_len(9, m);
        }
        if !self.public_key.is_empty() {
            len += prost_bytes::encoded_len(10, &self.public_key);
        }
        if !self.signature.is_empty() {
            len += prost_bytes::encoded_len(11, &self.signature);
        }
        if self.next_fusion_price != 0 {
            len += prost_uint64::encoded_len(12, &self.next_fusion_price);
        }
        if self.next_work_price != 0 {
            len += prost_uint64::encoded_len(13, &self.next_work_price);
        }
        len
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}
