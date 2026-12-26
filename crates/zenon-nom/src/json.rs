//! Iterative, stack-safe Go-parity JSON codecs for `AccountBlock`, `AccountBlockMarshal`,
//! `Momentum`, and `DetailedMomentum`, delegating scanning, case-folding, UTF-8 lossy
//! unquoting, byte-array merging, and slice backing-array reuse to `zenon_common::go_json`.

use std::fmt;
use std::io::Write as _;

use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_common::crypto::{decode_base64_go_std, encode_base64_std};
use zenon_common::encoding::hex::encode_hex_stack;
use zenon_common::go_json::{match_go_field, validate_json, GoJsonError, GoSliceBuf, JsonCursor};
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};

use crate::account_block::{AccountBlock, AccountBlockMarshal, DescendantBlockMarshals};
use crate::error::NomError;
use crate::momentum::{DetailedMomentum, Momentum};

pub(crate) const AB_JSON_FIELDS: &[&str] = &[
    "version",
    "chainIdentifier",
    "blockType",
    "hash",
    "previousHash",
    "height",
    "momentumAcknowledged",
    "address",
    "toAddress",
    "amount",
    "tokenStandard",
    "fromBlockHash",
    "descendantBlocks",
    "data",
    "fusedPlasma",
    "difficulty",
    "nonce",
    "basePlasma",
    "usedPlasma",
    "changesHash",
    "publicKey",
    "signature",
];

pub(crate) const MOM_JSON_FIELDS: &[&str] = &[
    "version",
    "chainIdentifier",
    "hash",
    "previousHash",
    "height",
    "timestamp",
    "data",
    "content",
    "changesHash",
    "publicKey",
    "signature",
    "nextFusionPrice",
    "nextWorkPrice",
];

const DM_JSON_FIELDS: &[&str] = &["blocks", "momentum"];
const HH_JSON_FIELDS: &[&str] = &["hash", "height"];
const AH_JSON_FIELDS: &[&str] = &["address", "hash", "height"];

#[inline]
fn map_json_err(err: GoJsonError) -> NomError {
    match err {
        GoJsonError::DepthExceeded => NomError::Json("exceeded max depth".into()),
        other => NomError::Json(other.to_string()),
    }
}

pub(crate) struct B64Bytes<'a>(pub &'a [u8]);
impl Serialize for B64Bytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode_base64_std(self.0))
    }
}

pub(crate) struct NullableB64Bytes<'a>(pub &'a [u8]);
impl Serialize for NullableB64Bytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.0.is_empty() {
            serializer.serialize_none()
        } else {
            serializer.serialize_str(&encode_base64_std(self.0))
        }
    }
}

#[inline]
pub(crate) fn merge_opt<'de, A: MapAccess<'de>, T: Deserialize<'de>>(
    map: &mut A,
    dst: &mut T,
) -> Result<(), A::Error> {
    if let Some(v) = map.next_value::<Option<T>>()? {
        *dst = v;
    }
    Ok(())
}

/// Trait implemented by types supporting Go `encoding/json` object-or-null in-place merging.
pub(crate) trait GoMapTarget {
    const EXPECTING: &'static str;
    fn on_null(&mut self) {}
    fn on_field<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error>;
}

/// Generic `DeserializeSeed` driving Go `encoding/json` object-or-null in-place merging.
pub(crate) struct GoMergeMap<'a, T: GoMapTarget>(pub &'a mut T);

impl<'de, T: GoMapTarget> DeserializeSeed<'de> for GoMergeMap<'_, T> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        struct V<'a, T>(&'a mut T);
        impl<'de, T: GoMapTarget> Visitor<'de> for V<'_, T> {
            type Value = ();
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(T::EXPECTING)
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                self.0.on_null();
                Ok(())
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
                self.0.on_null();
                Ok(())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                while let Some(key) = map.next_key::<String>()? {
                    self.0.on_field(&key, &mut map)?;
                }
                Ok(())
            }
        }
        deserializer.deserialize_any(V(self.0))
    }
}

/// `DeserializeSeed` decoding a Go `[]byte` JSON value (`null`, Base64 string, or `[u8 | null]`).
pub(crate) struct MergeGoJsonBytes<'a>(pub &'a mut Vec<u8>);

impl<'de> DeserializeSeed<'de> for MergeGoJsonBytes<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct V<'a>(&'a mut Vec<u8>);
        impl<'de> Visitor<'de> for V<'_> {
            type Value = ();
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a base64 string, byte array, or null")
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                self.0.clear();
                Ok(())
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
                self.0.clear();
                Ok(())
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<(), E> {
                if s.is_empty() {
                    self.0.clear();
                } else {
                    *self.0 = decode_base64_go_std(s).map_err(E::custom)?;
                }
                Ok(())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                let mut i = 0usize;
                while let Some(elem) = seq.next_element::<Option<u8>>()? {
                    match elem {
                        Some(b) if i < self.0.len() => self.0[i] = b,
                        Some(b) => self.0.push(b),
                        None if i >= self.0.len() => self.0.push(0),
                        None => {}
                    }
                    i += 1;
                }
                self.0.truncate(i);
                Ok(())
            }
        }
        deserializer.deserialize_any(V(self.0))
    }
}

// ---------------------------------------------------------------------------
// Iterative Go-parity JSON decoding over `zenon_common::go_json::JsonCursor`
// ---------------------------------------------------------------------------

fn for_each_field(
    cur: &mut JsonCursor<'_>,
    mut on_field: impl FnMut(&str, &mut JsonCursor<'_>) -> Result<(), NomError>,
) -> Result<bool, NomError> {
    let mut err_out: Option<NomError> = None;
    let res = cur.for_each_object_field(|key, c| {
        if let Err(e) = on_field(key, c) {
            err_out = Some(e);
            return Err(GoJsonError::Syntax(String::new()));
        }
        Ok(())
    });
    res.map_err(|e| err_out.unwrap_or_else(|| map_json_err(e)))
}

fn for_each_array_elem(
    cur: &mut JsonCursor<'_>,
    mut on_elem: impl FnMut(usize, &mut JsonCursor<'_>) -> Result<(), NomError>,
) -> Result<Option<usize>, NomError> {
    cur.skip_ws();
    if cur.try_consume_null().map_err(map_json_err)? {
        return Ok(None);
    }
    cur.expect_byte(b'[').map_err(map_json_err)?;
    let mut idx = 0usize;
    loop {
        cur.skip_ws();
        if cur.peek() == Some(b']') {
            cur.advance();
            return Ok(Some(idx));
        }
        if idx > 0 {
            cur.expect_byte(b',').map_err(map_json_err)?;
            cur.skip_ws();
        }
        on_elem(idx, cur)?;
        idx += 1;
    }
}

#[inline]
fn parse_u64_opt(cur: &mut JsonCursor<'_>, dst: &mut u64) -> Result<(), NomError> {
    if !cur.try_consume_null().map_err(map_json_err)? {
        *dst = cur.parse_u64().map_err(map_json_err)?;
    }
    Ok(())
}

#[inline]
fn parse_str_opt(cur: &mut JsonCursor<'_>, dst: &mut String) -> Result<(), NomError> {
    if !cur.try_consume_null().map_err(map_json_err)? {
        *dst = cur.parse_string().map_err(map_json_err)?;
    }
    Ok(())
}

#[inline]
fn parse_from_str_opt<T, E: fmt::Display>(
    cur: &mut JsonCursor<'_>,
    dst: &mut T,
    parse: fn(&str) -> Result<T, E>,
) -> Result<(), NomError> {
    if !cur.try_consume_null().map_err(map_json_err)? {
        let s = cur.parse_string().map_err(map_json_err)?;
        *dst = parse(&s).map_err(|e| NomError::Json(e.to_string()))?;
    }
    Ok(())
}

fn parse_hash_height_into(cur: &mut JsonCursor<'_>, dst: &mut HashHeight) -> Result<(), NomError> {
    for_each_field(cur, |key, c| match match_go_field(key, HH_JSON_FIELDS) {
        Some(0) => parse_from_str_opt(c, &mut dst.hash, Hash::from_hex),
        Some(1) => parse_u64_opt(c, &mut dst.height),
        _ => c.skip_value().map_err(map_json_err),
    })?;
    Ok(())
}

fn parse_account_header_into(
    cur: &mut JsonCursor<'_>,
    dst: &mut AccountHeader,
) -> Result<(), NomError> {
    if !for_each_field(cur, |key, c| match match_go_field(key, AH_JSON_FIELDS) {
        Some(0) => parse_from_str_opt(c, &mut dst.address, Address::parse),
        Some(1) => parse_from_str_opt(c, &mut dst.hash_height.hash, Hash::from_hex),
        Some(2) => parse_u64_opt(c, &mut dst.hash_height.height),
        _ => c.skip_value().map_err(map_json_err),
    })? {
        *dst = AccountHeader::default();
    }
    Ok(())
}

fn parse_momentum_content_into(
    cur: &mut JsonCursor<'_>,
    dst: &mut Vec<AccountHeader>,
) -> Result<(), NomError> {
    match for_each_array_elem(cur, |i, c| {
        if i >= dst.len() {
            dst.push(AccountHeader::default());
        }
        parse_account_header_into(c, &mut dst[i])
    })? {
        None => dst.clear(),
        Some(len) => dst.truncate(len),
    }
    Ok(())
}

fn parse_momentum_into(cur: &mut JsonCursor<'_>, dst: &mut Momentum) -> Result<(), NomError> {
    if !for_each_field(cur, |key, c| match match_go_field(key, MOM_JSON_FIELDS) {
        Some(0) => parse_u64_opt(c, &mut dst.version),
        Some(1) => parse_u64_opt(c, &mut dst.chain_identifier),
        Some(2) => parse_from_str_opt(c, &mut dst.hash, Hash::from_hex),
        Some(3) => parse_from_str_opt(c, &mut dst.previous_hash, Hash::from_hex),
        Some(4) => parse_u64_opt(c, &mut dst.height),
        Some(5) => parse_u64_opt(c, &mut dst.timestamp_unix),
        Some(6) => c.merge_go_bytes(&mut dst.data).map_err(map_json_err),
        Some(7) => parse_momentum_content_into(c, &mut dst.content.0),
        Some(8) => parse_from_str_opt(c, &mut dst.changes_hash, Hash::from_hex),
        Some(9) => c.merge_go_bytes(&mut dst.public_key).map_err(map_json_err),
        Some(10) => c.merge_go_bytes(&mut dst.signature).map_err(map_json_err),
        Some(11) => parse_u64_opt(c, &mut dst.next_fusion_price),
        Some(12) => parse_u64_opt(c, &mut dst.next_work_price),
        _ => c.skip_value().map_err(map_json_err),
    })? {
        *dst = Momentum::default();
    }
    Ok(())
}

fn slice_buf_from_descendants(
    desc: &mut DescendantBlockMarshals,
) -> GoSliceBuf<AccountBlockMarshal> {
    let mut buf = GoSliceBuf::default();
    let prev = std::mem::take(&mut desc.0);
    let len = prev.len();
    for (i, slot) in prev.into_iter().enumerate() {
        *buf.slot_mut(i) = slot;
    }
    buf.set_len(len);
    buf
}

fn parse_ab_non_desc_field(
    cur: &mut JsonCursor<'_>,
    block: &mut AccountBlockMarshal,
    idx: Option<usize>,
) -> Result<(), NomError> {
    match idx {
        Some(0) => parse_u64_opt(cur, &mut block.version),
        Some(1) => parse_u64_opt(cur, &mut block.chain_identifier),
        Some(2) => parse_u64_opt(cur, &mut block.block_type),
        Some(3) => parse_from_str_opt(cur, &mut block.hash, Hash::from_hex),
        Some(4) => parse_from_str_opt(cur, &mut block.previous_hash, Hash::from_hex),
        Some(5) => parse_u64_opt(cur, &mut block.height),
        Some(6) => parse_hash_height_into(cur, &mut block.momentum_acknowledged),
        Some(7) => parse_from_str_opt(cur, &mut block.address, Address::parse),
        Some(8) => parse_from_str_opt(cur, &mut block.to_address, Address::parse),
        Some(9) => parse_str_opt(cur, &mut block.amount),
        Some(10) => parse_from_str_opt(cur, &mut block.token_standard, ZenonTokenStandard::parse),
        Some(11) => parse_from_str_opt(cur, &mut block.from_block_hash, Hash::from_hex),
        Some(13) => cur.merge_go_bytes(&mut block.data).map_err(map_json_err),
        Some(14) => parse_u64_opt(cur, &mut block.fused_plasma),
        Some(15) => parse_u64_opt(cur, &mut block.difficulty),
        Some(16) => parse_str_opt(cur, &mut block.nonce),
        Some(17) => parse_u64_opt(cur, &mut block.base_plasma),
        Some(18) => parse_u64_opt(cur, &mut block.total_plasma),
        Some(19) => parse_from_str_opt(cur, &mut block.changes_hash, Hash::from_hex),
        Some(20) => cur
            .merge_go_bytes(&mut block.public_key)
            .map_err(map_json_err),
        Some(21) => cur
            .merge_go_bytes(&mut block.signature)
            .map_err(map_json_err),
        _ => cur.skip_value().map_err(map_json_err),
    }
}

fn parse_account_block_marshal_into(
    cur: &mut JsonCursor<'_>,
    mut initial: AccountBlockMarshal,
) -> Result<AccountBlockMarshal, NomError> {
    enum Frame {
        Obj(AccountBlockMarshal, GoSliceBuf<AccountBlockMarshal>, bool),
        Arr(AccountBlockMarshal, GoSliceBuf<AccountBlockMarshal>, usize),
    }

    cur.skip_ws();
    if cur.try_consume_null().map_err(map_json_err)? {
        return Ok(AccountBlockMarshal::empty());
    }
    cur.expect_byte(b'{').map_err(map_json_err)?;

    let init_desc = slice_buf_from_descendants(&mut initial.descendant_blocks);
    let mut stack = vec![Frame::Obj(initial, init_desc, true)];

    loop {
        match stack.last_mut().expect("stack non-empty") {
            Frame::Obj(block, desc_buf, first) => {
                cur.skip_ws();
                if cur.peek() == Some(b'}') {
                    cur.advance();
                    let Frame::Obj(mut block, desc_buf, _) = stack.pop().expect("non-empty") else {
                        unreachable!();
                    };
                    block.descendant_blocks = DescendantBlockMarshals(desc_buf.into_vec());
                    match stack.last_mut() {
                        None => return Ok(block),
                        Some(Frame::Arr(_, pbuf, index)) => {
                            *pbuf.slot_mut(*index) = Some(block);
                            *index += 1;
                        }
                        Some(Frame::Obj(..)) => unreachable!(),
                    }
                    continue;
                }
                if !*first {
                    cur.expect_byte(b',').map_err(map_json_err)?;
                    cur.skip_ws();
                }
                *first = false;

                let key = cur.parse_string().map_err(map_json_err)?;
                cur.skip_ws();
                cur.expect_byte(b':').map_err(map_json_err)?;
                cur.skip_ws();

                let field = match_go_field(&key, AB_JSON_FIELDS);
                if field == Some(12) {
                    if cur.try_consume_null().map_err(map_json_err)? {
                        desc_buf.clear();
                    } else {
                        cur.expect_byte(b'[').map_err(map_json_err)?;
                        let Frame::Obj(parent, desc_buf, _) = stack.pop().expect("non-empty")
                        else {
                            unreachable!();
                        };
                        stack.push(Frame::Arr(parent, desc_buf, 0));
                    }
                } else {
                    parse_ab_non_desc_field(cur, block, field)?;
                }
            }
            Frame::Arr(_, desc_buf, index) => {
                cur.skip_ws();
                if cur.peek() == Some(b']') {
                    cur.advance();
                    let final_len = *index;
                    let Frame::Arr(parent, mut desc_buf, _) = stack.pop().expect("non-empty")
                    else {
                        unreachable!();
                    };
                    if final_len == 0 {
                        desc_buf.clear();
                    } else {
                        desc_buf.set_len(final_len);
                    }
                    stack.push(Frame::Obj(parent, desc_buf, false));
                    continue;
                }
                if *index > 0 {
                    cur.expect_byte(b',').map_err(map_json_err)?;
                    cur.skip_ws();
                }
                if cur.try_consume_null().map_err(map_json_err)? {
                    *desc_buf.slot_mut(*index) = None;
                    *index += 1;
                } else {
                    cur.expect_byte(b'{').map_err(map_json_err)?;
                    let mut existing = desc_buf
                        .slot_mut(*index)
                        .take()
                        .unwrap_or_else(AccountBlockMarshal::empty);
                    let child_desc = slice_buf_from_descendants(&mut existing.descendant_blocks);
                    stack.push(Frame::Obj(existing, child_desc, true));
                }
            }
        }
    }
}

pub(crate) fn parse_account_block_marshal_json(
    input: &[u8],
) -> Result<AccountBlockMarshal, NomError> {
    validate_json(input).map_err(map_json_err)?;
    parse_account_block_marshal_into(&mut JsonCursor::new(input), AccountBlockMarshal::empty())
}

pub(crate) fn parse_momentum_json(input: &[u8]) -> Result<Momentum, NomError> {
    validate_json(input).map_err(map_json_err)?;
    let mut m = Momentum::default();
    parse_momentum_into(&mut JsonCursor::new(input), &mut m)?;
    Ok(m)
}

pub(crate) fn parse_detailed_momentum_json(input: &[u8]) -> Result<DetailedMomentum, NomError> {
    validate_json(input).map_err(map_json_err)?;
    let mut cur = JsonCursor::new(input);
    let mut momentum = Momentum::default();
    let mut account_blocks: Vec<AccountBlock> = Vec::new();

    for_each_field(&mut cur, |key, c| {
        match match_go_field(key, DM_JSON_FIELDS) {
            Some(1) => parse_momentum_into(c, &mut momentum),
            Some(0) => {
                let mut blocks = Vec::new();
                match for_each_array_elem(c, |idx, c| {
                    if c.try_consume_null().map_err(map_json_err)? {
                        return Err(NomError::Json(format!(
                            "account block at index {idx} is null"
                        )));
                    }
                    let aux = parse_account_block_marshal_into(c, AccountBlockMarshal::empty())?;
                    blocks.push(aux.into_validated_block()?);
                    Ok(())
                })? {
                    None => account_blocks.clear(),
                    Some(_) => account_blocks = blocks,
                }
                Ok(())
            }
            _ => c.skip_value().map_err(map_json_err),
        }
    })?;

    Ok(DetailedMomentum {
        momentum,
        account_blocks,
    })
}

// ---------------------------------------------------------------------------
// Unified iterative zero-clone JSON writer (`AccountBlock` & `AccountBlockMarshal`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum JsonBlockNode<'a> {
    Block(&'a AccountBlock),
    Marshal(&'a AccountBlockMarshal),
}

macro_rules! jfield {
    ($node:expr, $f:ident) => {
        match $node {
            JsonBlockNode::Block(b) => &b.$f,
            JsonBlockNode::Marshal(b) => &b.$f,
        }
    };
}

fn write_nullable_b64(out: &mut Vec<u8>, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.is_empty() {
        out.extend_from_slice(b"null");
        Ok(())
    } else {
        write!(out, "\"{}\"", encode_base64_std(bytes))
    }
}

fn write_json_block_tree(root: JsonBlockNode<'_>, out: &mut Vec<u8>) -> Result<(), NomError> {
    write_json_block_tree_io(root, out).map_err(|e| NomError::Json(e.to_string()))
}

fn write_json_block_tree_io(root: JsonBlockNode<'_>, out: &mut Vec<u8>) -> std::io::Result<()> {
    enum Step<'a> {
        Node(JsonBlockNode<'a>),
        Null,
        Comma,
        Tail(JsonBlockNode<'a>),
    }

    let mut stack = vec![Step::Node(root)];
    while let Some(step) = stack.pop() {
        match step {
            Step::Null => out.extend_from_slice(b"null"),
            Step::Comma => out.push(b','),
            Step::Node(n) => {
                let ma = jfield!(n, momentum_acknowledged);
                write!(
                    out,
                    "{{\"version\":{},\"chainIdentifier\":{},\"blockType\":{},\"hash\":\"{}\",\"previousHash\":\"{}\",\"height\":{},\"momentumAcknowledged\":{{\"hash\":\"{}\",\"height\":{}}},\"address\":\"{}\",\"toAddress\":\"{}\",\"amount\":",
                    jfield!(n, version),
                    jfield!(n, chain_identifier),
                    jfield!(n, block_type),
                    jfield!(n, hash),
                    jfield!(n, previous_hash),
                    jfield!(n, height),
                    ma.hash,
                    ma.height,
                    jfield!(n, address),
                    jfield!(n, to_address),
                )?;
                match n {
                    JsonBlockNode::Block(b) => write!(out, "\"{}\"", b.amount.to_dec_string())?,
                    JsonBlockNode::Marshal(b) => {
                        serde_json::to_writer(&mut *out, &b.amount)
                            .map_err(std::io::Error::other)?;
                    }
                }
                write!(
                    out,
                    ",\"tokenStandard\":\"{}\",\"fromBlockHash\":\"{}\",\"descendantBlocks\":[",
                    jfield!(n, token_standard),
                    jfield!(n, from_block_hash),
                )?;

                stack.push(Step::Tail(n));
                match n {
                    JsonBlockNode::Block(b) => {
                        for (i, child) in b.descendant_blocks.iter().enumerate().rev() {
                            stack.push(Step::Node(JsonBlockNode::Block(child)));
                            if i > 0 {
                                stack.push(Step::Comma);
                            }
                        }
                    }
                    JsonBlockNode::Marshal(b) => {
                        for (i, child) in b.descendant_blocks.iter().enumerate().rev() {
                            match child {
                                Some(c) => stack.push(Step::Node(JsonBlockNode::Marshal(c))),
                                None => stack.push(Step::Null),
                            }
                            if i > 0 {
                                stack.push(Step::Comma);
                            }
                        }
                    }
                }
            }
            Step::Tail(n) => {
                write!(
                    out,
                    "],\"data\":\"{}\",\"fusedPlasma\":{},\"difficulty\":{},\"nonce\":",
                    encode_base64_std(jfield!(n, data)),
                    jfield!(n, fused_plasma),
                    jfield!(n, difficulty),
                )?;
                match n {
                    JsonBlockNode::Block(b) => {
                        let hex = encode_hex_stack::<8, 16>(&b.nonce.data);
                        write!(out, "\"{}\"", std::str::from_utf8(&hex).expect("hex ASCII"))?;
                    }
                    JsonBlockNode::Marshal(b) => {
                        serde_json::to_writer(&mut *out, &b.nonce)
                            .map_err(std::io::Error::other)?;
                    }
                }
                write!(
                    out,
                    ",\"basePlasma\":{},\"usedPlasma\":{},\"changesHash\":\"{}\",\"publicKey\":",
                    jfield!(n, base_plasma),
                    jfield!(n, total_plasma),
                    jfield!(n, changes_hash),
                )?;
                write_nullable_b64(out, jfield!(n, public_key))?;
                out.extend_from_slice(b",\"signature\":");
                write_nullable_b64(out, jfield!(n, signature))?;
                out.push(b'}');
            }
        }
    }
    Ok(())
}

pub(crate) fn serialize_account_block_json(root: &AccountBlock) -> Result<Vec<u8>, NomError> {
    let mut out = Vec::with_capacity(512);
    write_json_block_tree(JsonBlockNode::Block(root), &mut out)?;
    Ok(out)
}

pub(crate) fn serialize_account_block_marshal_json(
    root: &AccountBlockMarshal,
) -> Result<Vec<u8>, NomError> {
    let mut out = Vec::with_capacity(512);
    write_json_block_tree(JsonBlockNode::Marshal(root), &mut out)?;
    Ok(out)
}

pub(crate) fn serialize_detailed_momentum_json(dm: &DetailedMomentum) -> Result<Vec<u8>, NomError> {
    let mom_bytes = serde_json::to_vec(&dm.momentum).map_err(|e| NomError::Json(e.to_string()))?;
    let mut out = Vec::with_capacity(mom_bytes.len() + dm.account_blocks.len() * 512 + 32);
    out.extend_from_slice(br#"{"blocks":["#);
    for (i, blk) in dm.account_blocks.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        write_json_block_tree(JsonBlockNode::Block(blk), &mut out)?;
    }
    out.extend_from_slice(br#"],"momentum":"#);
    out.extend_from_slice(&mom_bytes);
    out.push(b'}');
    Ok(out)
}
