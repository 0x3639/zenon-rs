//! Iterative, stack-safe Go-parity JSON codecs for `AccountBlock`, `AccountBlockMarshal`,
//! `Momentum`, and `DetailedMomentum`, delegating scanning and UTF-8 lossy unquoting to
//! `zenon_common::go_json`.
//!
//! A key may occur more than once. As in go-zenon-v1, every occurrence is decoded and checked on
//! its own where it is read, so a later one replaces an earlier one but never hides a bad one.

use std::fmt;
use std::io::Write as _;

use serde::de::{DeserializeSeed, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_common::crypto::{decode_base64_go_std, encode_base64_std};
use zenon_common::encoding::hex::encode_hex_stack;
use zenon_common::go_json::{match_go_field, validate_json, GoJsonError, JsonCursor};
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};

use crate::account_block::{AccountBlock, AccountBlockMarshal};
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

/// The field `key` names in an account block, momentum or hash-height, whose decoders fold ASCII
/// letters only (go-zenon-v1 `jsonx.MatchField`), unlike `encoding/json`.
pub(crate) fn match_ascii_field(key: &str, fields: &[&str]) -> Option<usize> {
    fields.iter().position(|f| f.eq_ignore_ascii_case(key))
}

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

/// A type read from a JSON object, field by field, or from null.
pub(crate) trait GoMapTarget {
    const EXPECTING: &'static str;
    fn on_field<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error>;
}

/// `DeserializeSeed` that reads an object into a [`GoMapTarget`]; null leaves it as it is.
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
                Ok(())
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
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

/// Decodes the Base64 text of `data`, `publicKey` or `signature`; null is empty. go-zenon-v1
/// takes no byte array here (`nom.decodeJSONBase64Nullable`).
pub(crate) fn decode_b64_opt(text: Option<String>) -> Result<Vec<u8>, NomError> {
    match text {
        Some(text) => decode_base64_go_std(&text).map_err(|e| NomError::Json(e.to_string())),
        None => Ok(Vec::new()),
    }
}

/// Reads a string or null with serde and converts it.
pub(crate) fn next_text<'de, A: MapAccess<'de>, T>(
    map: &mut A,
    convert: impl FnOnce(Option<String>) -> Result<T, NomError>,
) -> Result<T, A::Error> {
    convert(map.next_value()?).map_err(serde::de::Error::custom)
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

fn parse_text(cur: &mut JsonCursor<'_>) -> Result<Option<String>, NomError> {
    if cur.try_consume_null().map_err(map_json_err)? {
        return Ok(None);
    }
    cur.parse_string().map(Some).map_err(map_json_err)
}

fn parse_b64(cur: &mut JsonCursor<'_>) -> Result<Vec<u8>, NomError> {
    decode_b64_opt(parse_text(cur)?)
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

fn parse_hash_height(cur: &mut JsonCursor<'_>) -> Result<HashHeight, NomError> {
    let mut hh = HashHeight::default();
    for_each_field(cur, |key, c| match match_ascii_field(key, HH_JSON_FIELDS) {
        Some(0) => parse_from_str_opt(c, &mut hh.hash, Hash::from_hex),
        Some(1) => parse_u64_opt(c, &mut hh.height),
        _ => c.skip_value().map_err(map_json_err),
    })?;
    Ok(hh)
}

fn parse_account_header(cur: &mut JsonCursor<'_>) -> Result<AccountHeader, NomError> {
    let mut header = AccountHeader::default();
    for_each_field(cur, |key, c| match match_go_field(key, AH_JSON_FIELDS) {
        Some(0) => parse_from_str_opt(c, &mut header.address, Address::parse),
        Some(1) => parse_from_str_opt(c, &mut header.hash_height.hash, Hash::from_hex),
        Some(2) => parse_u64_opt(c, &mut header.hash_height.height),
        _ => c.skip_value().map_err(map_json_err),
    })?;
    Ok(header)
}

fn parse_momentum_content(cur: &mut JsonCursor<'_>) -> Result<Vec<AccountHeader>, NomError> {
    let mut content = Vec::new();
    for_each_array_elem(cur, |_, c| {
        content.push(parse_account_header(c)?);
        Ok(())
    })?;
    Ok(content)
}

fn parse_momentum(cur: &mut JsonCursor<'_>) -> Result<Momentum, NomError> {
    let mut m = Momentum::default();
    for_each_field(cur, |key, c| {
        match match_ascii_field(key, MOM_JSON_FIELDS) {
            Some(0) => parse_u64_opt(c, &mut m.version)?,
            Some(1) => parse_u64_opt(c, &mut m.chain_identifier)?,
            Some(2) => parse_from_str_opt(c, &mut m.hash, Hash::from_hex)?,
            Some(3) => parse_from_str_opt(c, &mut m.previous_hash, Hash::from_hex)?,
            Some(4) => parse_u64_opt(c, &mut m.height)?,
            Some(5) => parse_u64_opt(c, &mut m.timestamp_unix)?,
            Some(6) => m.data = parse_b64(c)?,
            Some(7) => m.content.0 = parse_momentum_content(c)?,
            Some(8) => parse_from_str_opt(c, &mut m.changes_hash, Hash::from_hex)?,
            Some(9) => m.public_key = parse_b64(c)?,
            Some(10) => m.signature = parse_b64(c)?,
            Some(11) => parse_u64_opt(c, &mut m.next_fusion_price)?,
            Some(12) => parse_u64_opt(c, &mut m.next_work_price)?,
            _ => c.skip_value().map_err(map_json_err)?,
        }
        Ok(())
    })?;
    Ok(m)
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
        Some(6) => {
            block.momentum_acknowledged = parse_hash_height(cur)?;
            Ok(())
        }
        Some(7) => parse_from_str_opt(cur, &mut block.address, Address::parse),
        Some(8) => parse_from_str_opt(cur, &mut block.to_address, Address::parse),
        Some(9) => block.set_amount(parse_text(cur)?),
        Some(10) => parse_from_str_opt(cur, &mut block.token_standard, ZenonTokenStandard::parse),
        Some(11) => parse_from_str_opt(cur, &mut block.from_block_hash, Hash::from_hex),
        Some(13) => {
            block.data = parse_b64(cur)?;
            Ok(())
        }
        Some(14) => parse_u64_opt(cur, &mut block.fused_plasma),
        Some(15) => parse_u64_opt(cur, &mut block.difficulty),
        Some(16) => block.set_nonce(parse_text(cur)?),
        Some(17) => parse_u64_opt(cur, &mut block.base_plasma),
        Some(18) => parse_u64_opt(cur, &mut block.total_plasma),
        Some(19) => parse_from_str_opt(cur, &mut block.changes_hash, Hash::from_hex),
        Some(20) => {
            block.public_key = parse_b64(cur)?;
            Ok(())
        }
        Some(21) => {
            block.signature = parse_b64(cur)?;
            Ok(())
        }
        _ => cur.skip_value().map_err(map_json_err),
    }
}

fn parse_account_block_marshal(cur: &mut JsonCursor<'_>) -> Result<AccountBlockMarshal, NomError> {
    /// A block whose fields are being read, or whose descendants are if `in_descendants`.
    struct Frame {
        block: AccountBlockMarshal,
        in_descendants: bool,
        first: bool,
    }
    impl Frame {
        fn new() -> Self {
            Self {
                block: AccountBlockMarshal::empty(),
                in_descendants: false,
                first: true,
            }
        }
    }

    cur.skip_ws();
    if cur.try_consume_null().map_err(map_json_err)? {
        return Ok(AccountBlockMarshal::empty());
    }
    cur.expect_byte(b'{').map_err(map_json_err)?;
    let mut stack = vec![Frame::new()];

    loop {
        let frame = stack.last_mut().expect("stack non-empty");
        cur.skip_ws();
        if frame.in_descendants {
            let index = frame.block.descendant_blocks.len();
            if cur.peek() == Some(b']') {
                cur.advance();
                frame.in_descendants = false;
                continue;
            }
            if index > 0 {
                cur.expect_byte(b',').map_err(map_json_err)?;
                cur.skip_ws();
            }
            if cur.try_consume_null().map_err(map_json_err)? {
                return Err(NomError::NullDescendant { index });
            }
            cur.expect_byte(b'{').map_err(map_json_err)?;
            stack.push(Frame::new());
            continue;
        }

        if cur.peek() == Some(b'}') {
            cur.advance();
            let block = stack.pop().expect("stack non-empty").block;
            let Some(parent) = stack.last_mut() else {
                return Ok(block);
            };
            block.require_nonce()?;
            parent.block.descendant_blocks.push(Some(block));
            continue;
        }
        if !frame.first {
            cur.expect_byte(b',').map_err(map_json_err)?;
            cur.skip_ws();
        }
        frame.first = false;

        let key = cur.parse_string().map_err(map_json_err)?;
        cur.skip_ws();
        cur.expect_byte(b':').map_err(map_json_err)?;
        cur.skip_ws();

        let field = match_ascii_field(&key, AB_JSON_FIELDS);
        if field == Some(12) {
            frame.block.descendant_blocks.clear();
            if !cur.try_consume_null().map_err(map_json_err)? {
                cur.expect_byte(b'[').map_err(map_json_err)?;
                frame.in_descendants = true;
            }
        } else {
            parse_ab_non_desc_field(cur, &mut frame.block, field)?;
        }
    }
}

pub(crate) fn parse_account_block_marshal_json(
    input: &[u8],
) -> Result<AccountBlockMarshal, NomError> {
    validate_json(input).map_err(map_json_err)?;
    parse_account_block_marshal(&mut JsonCursor::new(input))
}

pub(crate) fn parse_momentum_json(input: &[u8]) -> Result<Momentum, NomError> {
    validate_json(input).map_err(map_json_err)?;
    parse_momentum(&mut JsonCursor::new(input))
}

pub(crate) fn parse_detailed_momentum_json(input: &[u8]) -> Result<DetailedMomentum, NomError> {
    validate_json(input).map_err(map_json_err)?;
    let mut cur = JsonCursor::new(input);
    let mut momentum = Momentum::default();
    let mut account_blocks: Vec<AccountBlock> = Vec::new();

    for_each_field(&mut cur, |key, c| {
        match match_go_field(key, DM_JSON_FIELDS) {
            Some(1) => {
                momentum = parse_momentum(c)?;
                Ok(())
            }
            Some(0) => {
                let mut blocks = Vec::new();
                for_each_array_elem(c, |idx, c| {
                    if c.try_consume_null().map_err(map_json_err)? {
                        return Err(NomError::Json(format!(
                            "account block at index {idx} is null"
                        )));
                    }
                    blocks.push(parse_account_block_marshal(c)?.into_validated_block()?);
                    Ok(())
                })?;
                account_blocks = blocks;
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
