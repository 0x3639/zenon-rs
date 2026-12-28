//! Iterative, zero-`prost` Protobuf v3 wire definitions matching `chain/nom/protobuf.proto`.
//!
//! Tag 16 in [`AccountBlockProto`] is intentionally skipped to match Go's wire schema.
//! All wire primitives and iterative unknown-group skipping delegate to `zenon_common::protowire`.

use std::fmt;
use std::ops::Range;

use zenon_common::math::WireInt;
use zenon_common::protowire::{
    decode_bytes, decode_tag, decode_varint, encode_bytes_field, encode_tag, encode_u64_field,
    encode_varint, skip_field_iterative, varint_len, ProtoError, WireType,
};
use zenon_common::types::{
    AccountHeader, AccountHeaderProto, AddressProto, HashHeight, HashHeightProto, HashProto,
};

use crate::account_block::{
    eq_ab_fields, eq_tree_iter, fmt_ab_head, fmt_ab_tail, fmt_tree_debug, map_tree_iter,
    AccountBlock, MAX_DESCENDANT_DEPTH,
};
use crate::error::NomError;
use crate::momentum::Momentum;

/// Tag 13, wire type 2 (length-delimited): `(13 << 3) | 2 = 0x6a`.
const DESCENDANT_BLOCKS_TAG_BYTE: u8 = (13 << 3) | 2;

#[inline]
const fn tag_len(field_num: u32) -> usize {
    varint_len((field_num as u64) << 3)
}
#[inline]
const fn u64_len(field: u32, v: u64) -> usize {
    if v == 0 {
        0
    } else {
        tag_len(field) + varint_len(v)
    }
}
#[inline]
const fn bytes_len(field: u32, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        tag_len(field) + varint_len(len as u64) + len
    }
}
#[inline]
const fn msg_len(field: u32, inner: usize) -> usize {
    tag_len(field) + varint_len(inner as u64) + inner
}

#[inline]
fn opt_bytes_submsg_len(field: u32, bytes: Option<&[u8]>) -> usize {
    bytes.map_or(0, |b| msg_len(field, bytes_len(1, b.len())))
}
#[inline]
fn encode_bytes_submsg(field: u32, bytes: &[u8], out: &mut Vec<u8>) {
    encode_tag(field, WireType::Bytes, out);
    encode_varint(bytes_len(1, bytes.len()) as u64, out);
    encode_bytes_field(1, bytes, out);
}
#[inline]
fn encode_opt_bytes_submsg(field: u32, bytes: Option<&[u8]>, out: &mut Vec<u8>) {
    if let Some(b) = bytes {
        encode_bytes_submsg(field, b, out);
    }
}

trait ProtoSubMsg {
    fn inner_len(&self) -> usize;
    fn encode_inner(&self, out: &mut Vec<u8>);
}

#[inline]
fn opt_submsg_len<M: ProtoSubMsg>(field: u32, msg: Option<&M>) -> usize {
    msg.map_or(0, |m| msg_len(field, m.inner_len()))
}
#[inline]
fn encode_submsg<M: ProtoSubMsg>(field: u32, msg: &M, out: &mut Vec<u8>) {
    encode_tag(field, WireType::Bytes, out);
    encode_varint(msg.inner_len() as u64, out);
    msg.encode_inner(out);
}
#[inline]
fn encode_opt_submsg<M: ProtoSubMsg>(field: u32, msg: Option<&M>, out: &mut Vec<u8>) {
    if let Some(m) = msg {
        encode_submsg(field, m, out);
    }
}

impl ProtoSubMsg for HashHeight {
    #[inline]
    fn inner_len(&self) -> usize {
        msg_len(1, bytes_len(1, 32)) + u64_len(2, self.height)
    }
    #[inline]
    fn encode_inner(&self, out: &mut Vec<u8>) {
        encode_bytes_submsg(1, self.hash.as_bytes(), out);
        encode_u64_field(2, self.height, out);
    }
}

impl ProtoSubMsg for HashHeightProto {
    #[inline]
    fn inner_len(&self) -> usize {
        opt_bytes_submsg_len(1, self.hash.as_ref().map(|h| h.hash.as_slice()))
            + u64_len(2, self.height)
    }
    #[inline]
    fn encode_inner(&self, out: &mut Vec<u8>) {
        encode_opt_bytes_submsg(1, self.hash.as_ref().map(|h| h.hash.as_slice()), out);
        encode_u64_field(2, self.height, out);
    }
}

impl ProtoSubMsg for AccountHeader {
    #[inline]
    fn inner_len(&self) -> usize {
        msg_len(1, bytes_len(1, 20)) + msg_len(2, self.hash_height.inner_len())
    }
    #[inline]
    fn encode_inner(&self, out: &mut Vec<u8>) {
        encode_bytes_submsg(1, self.address.as_bytes(), out);
        encode_submsg(2, &self.hash_height, out);
    }
}

impl ProtoSubMsg for AccountHeaderProto {
    #[inline]
    fn inner_len(&self) -> usize {
        opt_bytes_submsg_len(1, self.address.as_ref().map(|a| a.address.as_slice()))
            + opt_submsg_len(2, self.hash_height.as_ref())
    }
    #[inline]
    fn encode_inner(&self, out: &mut Vec<u8>) {
        encode_opt_bytes_submsg(1, self.address.as_ref().map(|a| a.address.as_slice()), out);
        encode_opt_submsg(2, self.hash_height.as_ref(), out);
    }
}

// ---------------------------------------------------------------------------
// Unified iterative Protobuf tree encoder (`AccountBlock` & `AccountBlockProto`)
// ---------------------------------------------------------------------------

trait ProtoBlockNode: Sized {
    /// Encoded length without descendants, and without base and total plasma if `!with_plasma`.
    fn own_len(&self, with_plasma: bool) -> usize;
    fn encode_prefix(&self, out: &mut Vec<u8>);
    fn encode_suffix(&self, out: &mut Vec<u8>);
    fn children(&self) -> &[Self];
}

fn flatten_proto_sizes<T: ProtoBlockNode>(
    root: &T,
    with_plasma: bool,
) -> (Vec<&T>, Vec<Range<usize>>, Vec<usize>) {
    let mut nodes: Vec<&T> = vec![root];
    let mut child_ranges: Vec<Range<usize>> = Vec::new();
    let mut i = 0;
    while i < nodes.len() {
        let start = nodes.len();
        for child in nodes[i].children() {
            nodes.push(child);
        }
        child_ranges.push(start..nodes.len());
        i += 1;
    }
    let mut total_lens = vec![0usize; nodes.len()];
    for idx in (0..nodes.len()).rev() {
        let mut len = nodes[idx].own_len(with_plasma);
        for c in child_ranges[idx].clone() {
            let child_len = total_lens[c];
            len += 1 + varint_len(child_len as u64) + child_len;
        }
        total_lens[idx] = len;
    }
    (nodes, child_ranges, total_lens)
}

fn tree_proto_len<T: ProtoBlockNode>(root: &T, with_plasma: bool) -> usize {
    if root.children().is_empty() {
        return root.own_len(with_plasma);
    }
    flatten_proto_sizes(root, with_plasma).2[0]
}

fn encode_tree_proto<T: ProtoBlockNode>(root: &T) -> Vec<u8> {
    if root.children().is_empty() {
        let mut out = Vec::with_capacity(root.own_len(true));
        root.encode_prefix(&mut out);
        root.encode_suffix(&mut out);
        return out;
    }

    enum Step {
        Node(usize),
        ChildHeader(usize),
        Suffix(usize),
    }

    let (nodes, child_ranges, total_lens) = flatten_proto_sizes(root, true);
    let mut out = Vec::with_capacity(total_lens[0]);
    let mut stack = vec![Step::Node(0)];
    while let Some(step) = stack.pop() {
        match step {
            Step::Node(idx) => {
                nodes[idx].encode_prefix(&mut out);
                stack.push(Step::Suffix(idx));
                for c in child_ranges[idx].clone().rev() {
                    stack.push(Step::Node(c));
                    stack.push(Step::ChildHeader(c));
                }
            }
            Step::ChildHeader(c) => {
                out.push(DESCENDANT_BLOCKS_TAG_BYTE);
                encode_varint(total_lens[c] as u64, &mut out);
            }
            Step::Suffix(idx) => nodes[idx].encode_suffix(&mut out),
        }
    }
    out
}

/// Single source of truth for `AccountBlock` & `AccountBlockProto` wire tags (1..=23, tag 16 skipped).
macro_rules! impl_ab_proto_node {
    (
        $ty:ty,
        $s:ident =>
        hash: $hash:expr,
        prev: $prev:expr,
        ma: $ma:expr,
        addr: $addr:expr,
        to_addr: $to_addr:expr,
        amt_len: $amt_len:expr,
        encode_amt: |$out:ident| $encode_amt:expr,
        zts: $zts:expr,
        from_hash: $from_hash:expr,
        nonce: $nonce:expr,
        changes: $changes:expr
    ) => {
        impl ProtoBlockNode for $ty {
            fn own_len(&self, with_plasma: bool) -> usize {
                let $s = self;
                let plasma_len = if with_plasma {
                    u64_len(19, $s.base_plasma) + u64_len(20, $s.total_plasma)
                } else {
                    0
                };
                u64_len(1, $s.version)
                    + u64_len(2, $s.chain_identifier)
                    + u64_len(3, $s.block_type)
                    + opt_bytes_submsg_len(4, $hash)
                    + opt_bytes_submsg_len(5, $prev)
                    + u64_len(6, $s.height)
                    + opt_submsg_len(7, $ma)
                    + opt_bytes_submsg_len(8, $addr)
                    + opt_bytes_submsg_len(9, $to_addr)
                    + bytes_len(10, $amt_len)
                    + bytes_len(11, $zts.len())
                    + opt_bytes_submsg_len(12, $from_hash)
                    + bytes_len(14, $s.data.len())
                    + u64_len(15, $s.fused_plasma)
                    // Tag 16 intentionally skipped.
                    + u64_len(17, $s.difficulty)
                    + bytes_len(18, $nonce.len())
                    + plasma_len
                    + opt_bytes_submsg_len(21, $changes)
                    + bytes_len(22, $s.public_key.len())
                    + bytes_len(23, $s.signature.len())
            }

            fn encode_prefix(&self, $out: &mut Vec<u8>) {
                let $s = self;
                encode_u64_field(1, $s.version, $out);
                encode_u64_field(2, $s.chain_identifier, $out);
                encode_u64_field(3, $s.block_type, $out);
                encode_opt_bytes_submsg(4, $hash, $out);
                encode_opt_bytes_submsg(5, $prev, $out);
                encode_u64_field(6, $s.height, $out);
                encode_opt_submsg(7, $ma, $out);
                encode_opt_bytes_submsg(8, $addr, $out);
                encode_opt_bytes_submsg(9, $to_addr, $out);
                $encode_amt;
                encode_bytes_field(11, $zts, $out);
                encode_opt_bytes_submsg(12, $from_hash, $out);
            }

            fn encode_suffix(&self, out: &mut Vec<u8>) {
                let $s = self;
                encode_bytes_field(14, &$s.data, out);
                encode_u64_field(15, $s.fused_plasma, out);
                encode_u64_field(17, $s.difficulty, out);
                encode_bytes_field(18, $nonce, out);
                encode_u64_field(19, $s.base_plasma, out);
                encode_u64_field(20, $s.total_plasma, out);
                encode_opt_bytes_submsg(21, $changes, out);
                encode_bytes_field(22, &$s.public_key, out);
                encode_bytes_field(23, &$s.signature, out);
            }

            fn children(&self) -> &[Self] {
                &self.descendant_blocks
            }
        }
    };
}

impl_ab_proto_node!(
    AccountBlock,
    s =>
    hash: Some(s.hash.as_bytes().as_slice()),
    prev: Some(s.previous_hash.as_bytes().as_slice()),
    ma: Some(&s.momentum_acknowledged),
    addr: Some(s.address.as_bytes().as_slice()),
    to_addr: Some(s.to_address.as_bytes().as_slice()),
    amt_len: match &s.amount {
        WireInt::Inline { .. } => 32,
        WireInt::Oversized { mag_be, .. } => mag_be.len(),
    },
    encode_amt: |out| match &s.amount {
        WireInt::Inline { mag, .. } => encode_bytes_field(10, &mag.to_be_bytes_32(), out),
        WireInt::Oversized { mag_be, .. } => encode_bytes_field(10, mag_be, out),
    },
    zts: s.token_standard.bytes(),
    from_hash: Some(s.from_block_hash.as_bytes().as_slice()),
    nonce: s.nonce.serialize(),
    changes: Some(s.changes_hash.as_bytes().as_slice())
);

pub(crate) fn account_block_proto_encoded_len(root: &AccountBlock, with_plasma: bool) -> usize {
    tree_proto_len(root, with_plasma)
}

pub(crate) fn encode_account_block_proto_direct(root: &AccountBlock) -> Vec<u8> {
    encode_tree_proto(root)
}

/// Single source of truth for `Momentum` & `MomentumProto` wire tags (1..=13).
macro_rules! mom_proto_len {
    ($m:expr, ts: $ts:expr, hash: $h:expr, prev: $p:expr, content: $c:expr, changes: $ch:expr) => {{
        let content_len: usize = $c.iter().map(|ah| msg_len(8, ah.inner_len())).sum();
        u64_len(1, $m.version)
            + u64_len(2, $m.chain_identifier)
            + opt_bytes_submsg_len(3, $h)
            + opt_bytes_submsg_len(4, $p)
            + u64_len(5, $m.height)
            + u64_len(6, $ts)
            + bytes_len(7, $m.data.len())
            + content_len
            + opt_bytes_submsg_len(9, $ch)
            + bytes_len(10, $m.public_key.len())
            + bytes_len(11, $m.signature.len())
            + u64_len(12, $m.next_fusion_price)
            + u64_len(13, $m.next_work_price)
    }};
}

macro_rules! mom_proto_encode {
    ($m:expr, $cap:expr, ts: $ts:expr, hash: $h:expr, prev: $p:expr, content: $c:expr, changes: $ch:expr) => {{
        let mut out = Vec::with_capacity($cap);
        encode_u64_field(1, $m.version, &mut out);
        encode_u64_field(2, $m.chain_identifier, &mut out);
        encode_opt_bytes_submsg(3, $h, &mut out);
        encode_opt_bytes_submsg(4, $p, &mut out);
        encode_u64_field(5, $m.height, &mut out);
        encode_u64_field(6, $ts, &mut out);
        encode_bytes_field(7, &$m.data, &mut out);
        for ah in $c {
            encode_submsg(8, ah, &mut out);
        }
        encode_opt_bytes_submsg(9, $ch, &mut out);
        encode_bytes_field(10, &$m.public_key, &mut out);
        encode_bytes_field(11, &$m.signature, &mut out);
        encode_u64_field(12, $m.next_fusion_price, &mut out);
        encode_u64_field(13, $m.next_work_price, &mut out);
        out
    }};
}

pub(crate) fn momentum_proto_encoded_len(m: &Momentum) -> usize {
    mom_proto_len!(
        m,
        ts: m.timestamp_unix,
        hash: Some(m.hash.as_bytes().as_slice()),
        prev: Some(m.previous_hash.as_bytes().as_slice()),
        content: &m.content,
        changes: Some(m.changes_hash.as_bytes().as_slice())
    )
}

pub(crate) fn encode_momentum_proto_direct(m: &Momentum) -> Vec<u8> {
    mom_proto_encode!(
        m,
        momentum_proto_encoded_len(m),
        ts: m.timestamp_unix,
        hash: Some(m.hash.as_bytes().as_slice()),
        prev: Some(m.previous_hash.as_bytes().as_slice()),
        content: &m.content,
        changes: Some(m.changes_hash.as_bytes().as_slice())
    )
}

// ---------------------------------------------------------------------------
// AccountBlockProto
// ---------------------------------------------------------------------------

/// Mirrors `message AccountBlockProto` from `chain/nom/protobuf.proto` (tag 16 skipped).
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

impl_ab_proto_node!(
    AccountBlockProto,
    s =>
    hash: s.hash.as_ref().map(|m| m.hash.as_slice()),
    prev: s.previous_hash.as_ref().map(|m| m.hash.as_slice()),
    ma: s.momentum_acknowledged.as_ref(),
    addr: s.address.as_ref().map(|m| m.address.as_slice()),
    to_addr: s.to_address.as_ref().map(|m| m.address.as_slice()),
    amt_len: s.amount.len(),
    encode_amt: |out| encode_bytes_field(10, &s.amount, out),
    zts: &s.token_standard[..],
    from_hash: s.from_block_hash.as_ref().map(|m| m.hash.as_slice()),
    nonce: &s.nonce[..],
    changes: s.changes_hash.as_ref().map(|m| m.hash.as_slice())
);

impl AccountBlockProto {
    pub fn decode(data: &[u8]) -> Result<Self, NomError> {
        Self::decode_iterative(data, MAX_DESCENDANT_DEPTH)
    }

    pub fn decode_iterative(data: &[u8], max_depth: usize) -> Result<Self, NomError> {
        if max_depth == 0 {
            return Err(NomError::ProtobufRecursionDepth(
                "exceeded maximum recursion depth".into(),
            ));
        }

        struct Frame<'a> {
            proto: AccountBlockProto,
            slice: &'a [u8],
            budget: usize,
        }

        let mut stack = vec![Frame {
            proto: AccountBlockProto::default(),
            slice: data,
            budget: max_depth - 1,
        }];

        loop {
            let top = stack.last_mut().expect("stack non-empty");
            if top.slice.is_empty() {
                let done = stack.pop().expect("stack non-empty").proto;
                if let Some(parent) = stack.last_mut() {
                    parent.proto.descendant_blocks.push(done);
                    continue;
                }
                return Ok(done);
            }
            let (tag, wt) = decode_tag(&mut top.slice).map_err(map_proto_err)?;
            if tag == 13 && wt == WireType::Bytes {
                let child_slice = take_submsg(&mut top.slice, top.budget)?;
                let next_budget = top.budget - 1;
                stack.push(Frame {
                    proto: AccountBlockProto::default(),
                    slice: child_slice,
                    budget: next_budget,
                });
            } else {
                let budget = top.budget;
                merge_account_block_field(&mut top.proto, tag, wt, &mut top.slice, budget)?;
            }
        }
    }

    #[must_use]
    pub fn encoded_len(&self) -> usize {
        tree_proto_len(self, true)
    }

    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        encode_tree_proto(self)
    }

    pub fn clear(&mut self) {
        let mut stack = std::mem::take(&mut self.descendant_blocks);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.descendant_blocks);
        }
        *self = Self::default();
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
        map_tree_iter(
            self,
            |s| AccountBlockProto {
                version: s.version,
                chain_identifier: s.chain_identifier,
                block_type: s.block_type,
                hash: s.hash.clone(),
                previous_hash: s.previous_hash.clone(),
                height: s.height,
                momentum_acknowledged: s.momentum_acknowledged.clone(),
                address: s.address.clone(),
                to_address: s.to_address.clone(),
                amount: s.amount.clone(),
                token_standard: s.token_standard.clone(),
                from_block_hash: s.from_block_hash.clone(),
                descendant_blocks: Vec::with_capacity(s.descendant_blocks.len()),
                data: s.data.clone(),
                fused_plasma: s.fused_plasma,
                difficulty: s.difficulty,
                nonce: s.nonce.clone(),
                base_plasma: s.base_plasma,
                total_plasma: s.total_plasma,
                changes_hash: s.changes_hash.clone(),
                public_key: s.public_key.clone(),
                signature: s.signature.clone(),
            },
            |s| &s.descendant_blocks,
            |p, c| p.descendant_blocks.push(c),
        )
    }
}

impl PartialEq for AccountBlockProto {
    fn eq(&self, other: &Self) -> bool {
        eq_tree_iter(
            self,
            other,
            |a, b| eq_ab_fields!(a, b),
            |n| &n.descendant_blocks,
        )
    }
}
impl Eq for AccountBlockProto {}

impl fmt::Debug for AccountBlockProto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_tree_debug(
            std::slice::from_ref(self),
            |pb, f| {
                fmt_ab_head!(f, "AccountBlockProto", pb)?;
                f.write_str("[")
            },
            |pb| &pb.descendant_blocks,
            |pb, f| fmt_ab_tail!(f, "]", pb),
            f,
        )
    }
}

// ---------------------------------------------------------------------------
// MomentumProto
// ---------------------------------------------------------------------------

/// Mirrors `message MomentumProto` from `chain/nom/protobuf.proto`.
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
    pub fn decode(data: &[u8]) -> Result<Self, NomError> {
        Self::decode_iterative(data, MAX_DESCENDANT_DEPTH)
    }

    pub fn decode_iterative(data: &[u8], max_depth: usize) -> Result<Self, NomError> {
        Self::decode_fields(data, max_depth, true)
    }

    /// Decodes every field except `content` (left empty). The length framing of each content
    /// entry is still checked; the entries themselves are not looked at.
    pub(crate) fn decode_without_content(data: &[u8], max_depth: usize) -> Result<Self, NomError> {
        Self::decode_fields(data, max_depth, false)
    }

    fn decode_fields(
        mut data: &[u8],
        max_depth: usize,
        with_content: bool,
    ) -> Result<Self, NomError> {
        if max_depth == 0 {
            return Err(NomError::ProtobufRecursionDepth(
                "exceeded maximum recursion depth".into(),
            ));
        }
        let budget = max_depth - 1;
        let mut pb = Self::default();
        while !data.is_empty() {
            let (tag, wt) = decode_tag(&mut data).map_err(map_proto_err)?;
            match (tag, wt) {
                (1, WireType::Varint) => pb.version = read_u64(&mut data)?,
                (2, WireType::Varint) => pb.chain_identifier = read_u64(&mut data)?,
                (3, WireType::Bytes) => merge_hash_field(&mut pb.hash, &mut data, budget)?,
                (4, WireType::Bytes) => merge_hash_field(&mut pb.previous_hash, &mut data, budget)?,
                (5, WireType::Varint) => pb.height = read_u64(&mut data)?,
                (6, WireType::Varint) => pb.timestamp = read_u64(&mut data)?,
                (7, WireType::Bytes) => pb.data = read_vec(&mut data)?,
                (8, WireType::Bytes) if with_content => {
                    merge_account_header_field(&mut pb.content, &mut data, budget)?;
                }
                (8, WireType::Bytes) => {
                    decode_bytes(&mut data).map_err(map_proto_err)?;
                }
                (9, WireType::Bytes) => merge_hash_field(&mut pb.changes_hash, &mut data, budget)?,
                (10, WireType::Bytes) => pb.public_key = read_vec(&mut data)?,
                (11, WireType::Bytes) => pb.signature = read_vec(&mut data)?,
                (12, WireType::Varint) => pb.next_fusion_price = read_u64(&mut data)?,
                (13, WireType::Varint) => pb.next_work_price = read_u64(&mut data)?,
                _ => skip_field_iterative(wt, tag, &mut data).map_err(map_proto_err)?,
            }
        }
        Ok(pb)
    }

    #[must_use]
    pub fn encoded_len(&self) -> usize {
        mom_proto_len!(
            self,
            ts: self.timestamp,
            hash: self.hash.as_ref().map(|m| m.hash.as_slice()),
            prev: self.previous_hash.as_ref().map(|m| m.hash.as_slice()),
            content: &self.content,
            changes: self.changes_hash.as_ref().map(|m| m.hash.as_slice())
        )
    }

    #[must_use]
    pub fn encode_to_vec(&self) -> Vec<u8> {
        mom_proto_encode!(
            self,
            self.encoded_len(),
            ts: self.timestamp,
            hash: self.hash.as_ref().map(|m| m.hash.as_slice()),
            prev: self.previous_hash.as_ref().map(|m| m.hash.as_slice()),
            content: &self.content,
            changes: self.changes_hash.as_ref().map(|m| m.hash.as_slice())
        )
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

// ---------------------------------------------------------------------------
// Submessage decode helpers (Go-parity depth budget + group skip)
// ---------------------------------------------------------------------------

#[inline]
fn map_proto_err(err: ProtoError) -> NomError {
    NomError::ProtobufDecode(err.to_string())
}
#[inline]
fn read_u64(src: &mut &[u8]) -> Result<u64, NomError> {
    decode_varint(src).map_err(map_proto_err)
}
#[inline]
fn read_vec(src: &mut &[u8]) -> Result<Vec<u8>, NomError> {
    Ok(decode_bytes(src).map_err(map_proto_err)?.to_vec())
}

#[inline]
fn take_submsg<'a>(src: &mut &'a [u8], budget: usize) -> Result<&'a [u8], NomError> {
    let sub = decode_bytes(src).map_err(map_proto_err)?;
    if budget == 0 {
        return Err(NomError::ProtobufRecursionDepth(
            "exceeded maximum recursion depth".into(),
        ));
    }
    Ok(sub)
}

fn merge_single_bytes_submsg(
    src: &mut &[u8],
    budget: usize,
    dst: &mut Vec<u8>,
) -> Result<(), NomError> {
    let mut sub = take_submsg(src, budget)?;
    while !sub.is_empty() {
        let (tag, wt) = decode_tag(&mut sub).map_err(map_proto_err)?;
        if tag == 1 && wt == WireType::Bytes {
            *dst = read_vec(&mut sub)?;
        } else {
            skip_field_iterative(wt, tag, &mut sub).map_err(map_proto_err)?;
        }
    }
    Ok(())
}

fn merge_hash_field(
    slot: &mut Option<HashProto>,
    src: &mut &[u8],
    budget: usize,
) -> Result<(), NomError> {
    merge_single_bytes_submsg(
        src,
        budget,
        &mut slot.get_or_insert_with(HashProto::default).hash,
    )
}

fn merge_address_field(
    slot: &mut Option<AddressProto>,
    src: &mut &[u8],
    budget: usize,
) -> Result<(), NomError> {
    merge_single_bytes_submsg(
        src,
        budget,
        &mut slot.get_or_insert_with(AddressProto::default).address,
    )
}

fn merge_hash_height_field(
    slot: &mut Option<HashHeightProto>,
    src: &mut &[u8],
    budget: usize,
) -> Result<(), NomError> {
    let mut sub = take_submsg(src, budget)?;
    let target = slot.get_or_insert_with(HashHeightProto::default);
    while !sub.is_empty() {
        let (tag, wt) = decode_tag(&mut sub).map_err(map_proto_err)?;
        match (tag, wt) {
            (1, WireType::Bytes) => merge_hash_field(&mut target.hash, &mut sub, budget - 1)?,
            (2, WireType::Varint) => target.height = read_u64(&mut sub)?,
            _ => skip_field_iterative(wt, tag, &mut sub).map_err(map_proto_err)?,
        }
    }
    Ok(())
}

fn merge_account_header_field(
    out: &mut Vec<AccountHeaderProto>,
    src: &mut &[u8],
    budget: usize,
) -> Result<(), NomError> {
    let mut sub = take_submsg(src, budget)?;
    let mut header = AccountHeaderProto::default();
    while !sub.is_empty() {
        let (tag, wt) = decode_tag(&mut sub).map_err(map_proto_err)?;
        match (tag, wt) {
            (1, WireType::Bytes) => merge_address_field(&mut header.address, &mut sub, budget - 1)?,
            (2, WireType::Bytes) => {
                merge_hash_height_field(&mut header.hash_height, &mut sub, budget - 1)?;
            }
            _ => skip_field_iterative(wt, tag, &mut sub).map_err(map_proto_err)?,
        }
    }
    out.push(header);
    Ok(())
}

fn merge_account_block_field(
    pb: &mut AccountBlockProto,
    tag: u32,
    wt: WireType,
    src: &mut &[u8],
    budget: usize,
) -> Result<(), NomError> {
    match (tag, wt) {
        (1, WireType::Varint) => pb.version = read_u64(src)?,
        (2, WireType::Varint) => pb.chain_identifier = read_u64(src)?,
        (3, WireType::Varint) => pb.block_type = read_u64(src)?,
        (4, WireType::Bytes) => merge_hash_field(&mut pb.hash, src, budget)?,
        (5, WireType::Bytes) => merge_hash_field(&mut pb.previous_hash, src, budget)?,
        (6, WireType::Varint) => pb.height = read_u64(src)?,
        (7, WireType::Bytes) => {
            merge_hash_height_field(&mut pb.momentum_acknowledged, src, budget)?
        }
        (8, WireType::Bytes) => merge_address_field(&mut pb.address, src, budget)?,
        (9, WireType::Bytes) => merge_address_field(&mut pb.to_address, src, budget)?,
        (10, WireType::Bytes) => {
            pb.amount = read_vec(src)?;
            // Every one is checked, since a later one takes its place.
            if pb.amount.len() > 32 {
                return Err(NomError::AmountBytesTooLong);
            }
        }
        (11, WireType::Bytes) => pb.token_standard = read_vec(src)?,
        (12, WireType::Bytes) => merge_hash_field(&mut pb.from_block_hash, src, budget)?,
        (14, WireType::Bytes) => pb.data = read_vec(src)?,
        (15, WireType::Varint) => pb.fused_plasma = read_u64(src)?,
        (17, WireType::Varint) => pb.difficulty = read_u64(src)?,
        (18, WireType::Bytes) => pb.nonce = read_vec(src)?,
        (19, WireType::Varint) => pb.base_plasma = read_u64(src)?,
        (20, WireType::Varint) => pb.total_plasma = read_u64(src)?,
        (21, WireType::Bytes) => merge_hash_field(&mut pb.changes_hash, src, budget)?,
        (22, WireType::Bytes) => pb.public_key = read_vec(src)?,
        (23, WireType::Bytes) => pb.signature = read_vec(src)?,
        _ => skip_field_iterative(wt, tag, src).map_err(map_proto_err)?,
    }
    Ok(())
}
