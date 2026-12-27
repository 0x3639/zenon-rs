//! Stack-safe, Go-exact RLP codecs for `Nonce`, `AccountBlock`, `MomentumContent`,
//! `Momentum`, and `DetailedMomentum`, built directly on `zenon_common::rlp`.

use std::ops::Range;

use zenon_common::math::WireInt;
use zenon_common::rlp::{self, RlpError, MAX_RLP_FRAME};
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};

use crate::account_block::{AccountBlock, Nonce, MAX_DESCENDANT_DEPTH, NONCE_SIZE};
use crate::content::MomentumContent;
use crate::error::NomError;
use crate::momentum::{DetailedMomentum, Momentum};

#[inline]
const fn u64_rlp_len(v: u64) -> usize {
    if v < 0x80 {
        1
    } else {
        1 + ((u64::BITS - v.leading_zeros()).div_ceil(8) as usize)
    }
}

#[inline]
fn wire_int_rlp_len(v: &WireInt) -> usize {
    match v {
        WireInt::Inline { mag, .. } => {
            let mut scratch = [0u8; 32];
            rlp::bytes_encoded_len(mag.to_minimal_be(&mut scratch))
        }
        WireInt::Oversized { mag_be, .. } => rlp::bytes_encoded_len(mag_be),
    }
}

#[inline]
fn map_rlp_err(err: RlpError) -> NomError {
    match err {
        RlpError::DepthExceeded => {
            NomError::RlpDecode("descendant blocks nested deeper than max depth".into())
        }
        RlpError::NegativeInteger => NomError::RlpNegativeAmount,
        other => NomError::RlpDecode(other.to_string()),
    }
}

fn decode_exact_framed<T>(
    bytes: &[u8],
    f: impl FnOnce(&mut &[u8]) -> Result<T, RlpError>,
) -> Result<T, NomError> {
    if bytes.len() > MAX_RLP_FRAME {
        return Err(NomError::RlpDecode(
            RlpError::FrameTooLarge(bytes.len()).to_string(),
        ));
    }
    let mut slice = bytes;
    let val = f(&mut slice).map_err(map_rlp_err)?;
    if !slice.is_empty() {
        return Err(map_rlp_err(RlpError::TrailingBytes));
    }
    Ok(val)
}

fn decode_exact_list<T>(
    bytes: &[u8],
    mut elem: impl FnMut(&mut &[u8]) -> Result<T, RlpError>,
) -> Result<Vec<T>, NomError> {
    decode_exact_framed(bytes, |slice| {
        let mut payload = rlp::decode_list_payload(slice)?;
        let mut items = Vec::new();
        while !payload.is_empty() {
            items.push(elem(&mut payload)?);
        }
        Ok(items)
    })
}

// ---------------------------------------------------------------------------
// Nonce: 1-element list wrapping an 8-byte string (`[[8 bytes]]`, 10 bytes)
// ---------------------------------------------------------------------------

impl Nonce {
    #[inline]
    #[must_use]
    pub const fn rlp_encoded_len(&self) -> usize {
        1 + 1 + NONCE_SIZE
    }

    #[inline]
    pub fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_list_header(1 + NONCE_SIZE, out);
        rlp::encode_bytes(&self.data, out);
    }

    pub fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let data = rlp::decode_fixed_bytes::<NONCE_SIZE>(&mut payload)?;
        if !payload.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(Self { data })
    }

    #[must_use]
    pub fn encode_rlp(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rlp_encoded_len());
        self.rlp_encode(&mut out);
        out
    }

    pub fn decode_rlp(bytes: &[u8]) -> Result<Self, NomError> {
        decode_exact_framed(bytes, Self::rlp_decode)
    }
}

// ---------------------------------------------------------------------------
// MomentumContent: RLP list of AccountHeader
// ---------------------------------------------------------------------------

impl MomentumContent {
    fn rlp_payload_len(&self) -> usize {
        self.0.iter().map(AccountHeader::rlp_encoded_len).sum()
    }

    #[must_use]
    pub fn rlp_encoded_len(&self) -> usize {
        let payload = self.rlp_payload_len();
        rlp::list_header_len(payload) + payload
    }

    pub fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_list_header(self.rlp_payload_len(), out);
        for header in &self.0 {
            header.rlp_encode(out);
        }
    }

    pub fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        let mut headers = Vec::new();
        while !payload.is_empty() {
            headers.push(AccountHeader::rlp_decode(&mut payload)?);
        }
        Ok(Self(headers))
    }
}

// ---------------------------------------------------------------------------
// AccountBlock: Iterative (heap-stack) RLP encode, size & decode
// ---------------------------------------------------------------------------

#[inline]
fn scalar_fields_rlp_len(node: &AccountBlock) -> usize {
    u64_rlp_len(node.version)
        + u64_rlp_len(node.chain_identifier)
        + u64_rlp_len(node.block_type)
        + node.hash.rlp_encoded_len()
        + node.previous_hash.rlp_encoded_len()
        + u64_rlp_len(node.height)
        + node.momentum_acknowledged.rlp_encoded_len()
        + node.address.rlp_encoded_len()
        + node.to_address.rlp_encoded_len()
        + wire_int_rlp_len(&node.amount)
        + node.token_standard.rlp_encoded_len()
        + node.from_block_hash.rlp_encoded_len()
        + rlp::bytes_encoded_len(&node.data)
        + u64_rlp_len(node.fused_plasma)
        + u64_rlp_len(node.difficulty)
        + node.nonce.rlp_encoded_len()
        + u64_rlp_len(node.base_plasma)
        + u64_rlp_len(node.total_plasma)
        + node.changes_hash.rlp_encoded_len()
        + rlp::bytes_encoded_len(&node.public_key)
        + rlp::bytes_encoded_len(&node.signature)
}

#[inline]
fn emit_block_head(node: &AccountBlock, out: &mut Vec<u8>) {
    rlp::encode_u64(node.version, out);
    rlp::encode_u64(node.chain_identifier, out);
    rlp::encode_u64(node.block_type, out);
    node.hash.rlp_encode(out);
    node.previous_hash.rlp_encode(out);
    rlp::encode_u64(node.height, out);
    node.momentum_acknowledged.rlp_encode(out);
    node.address.rlp_encode(out);
    node.to_address.rlp_encode(out);
    let _ = rlp::encode_wire_int(&node.amount, out);
    node.token_standard.rlp_encode(out);
    node.from_block_hash.rlp_encode(out);
}

#[inline]
fn emit_block_tail(node: &AccountBlock, out: &mut Vec<u8>) {
    rlp::encode_bytes(&node.data, out);
    rlp::encode_u64(node.fused_plasma, out);
    rlp::encode_u64(node.difficulty, out);
    node.nonce.rlp_encode(out);
    rlp::encode_u64(node.base_plasma, out);
    rlp::encode_u64(node.total_plasma, out);
    node.changes_hash.rlp_encode(out);
    rlp::encode_bytes(&node.public_key, out);
    rlp::encode_bytes(&node.signature, out);
}

struct BlockRlpPlan<'a> {
    nodes: Vec<&'a AccountBlock>,
    child_ranges: Vec<Range<usize>>,
    block_payload_lens: Vec<usize>,
    desc_payload_lens: Vec<usize>,
    total_lens: Vec<usize>,
}

#[inline]
fn check_rlp_node(node: &AccountBlock, depth: usize, max_depth: usize) -> Result<(), NomError> {
    if node.amount.is_negative() {
        return Err(NomError::RlpNegativeAmount);
    }
    if !node.descendant_blocks.is_empty() && depth + 1 > max_depth {
        return Err(NomError::DescendantDepthExceeded { max: max_depth });
    }
    Ok(())
}

impl<'a> BlockRlpPlan<'a> {
    fn build(root: &'a AccountBlock, max_depth: usize, validate: bool) -> Result<Self, NomError> {
        let mut nodes: Vec<&'a AccountBlock> = vec![root];
        let mut depths: Vec<usize> = vec![0];
        let mut child_ranges: Vec<Range<usize>> = Vec::new();
        let mut i = 0;
        while i < nodes.len() {
            let (node, depth) = (nodes[i], depths[i]);
            if validate {
                check_rlp_node(node, depth, max_depth)?;
            }
            let start = nodes.len();
            for child in &node.descendant_blocks {
                nodes.push(child);
                depths.push(depth + 1);
            }
            child_ranges.push(start..nodes.len());
            i += 1;
        }

        let n = nodes.len();
        let mut desc_payload_lens = vec![0usize; n];
        let mut block_payload_lens = vec![0usize; n];
        let mut total_lens = vec![0usize; n];
        for idx in (0..n).rev() {
            let desc_payload: usize = child_ranges[idx].clone().map(|c| total_lens[c]).sum();
            desc_payload_lens[idx] = desc_payload;
            let block_payload = scalar_fields_rlp_len(nodes[idx])
                + rlp::list_header_len(desc_payload)
                + desc_payload;
            block_payload_lens[idx] = block_payload;
            total_lens[idx] = rlp::list_header_len(block_payload) + block_payload;
        }
        Ok(Self {
            nodes,
            child_ranges,
            block_payload_lens,
            desc_payload_lens,
            total_lens,
        })
    }

    fn emit(&self, out: &mut Vec<u8>) {
        enum Step {
            Head(usize),
            Tail(usize),
        }
        let mut stack = vec![Step::Head(0)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Head(idx) => {
                    rlp::encode_list_header(self.block_payload_lens[idx], out);
                    emit_block_head(self.nodes[idx], out);
                    rlp::encode_list_header(self.desc_payload_lens[idx], out);
                    stack.push(Step::Tail(idx));
                    for c in self.child_ranges[idx].clone().rev() {
                        stack.push(Step::Head(c));
                    }
                }
                Step::Tail(idx) => emit_block_tail(self.nodes[idx], out),
            }
        }
    }
}

pub fn validate_account_block_rlp(block: &AccountBlock) -> Result<(), NomError> {
    let mut stack = vec![(block, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        check_rlp_node(node, depth, MAX_DESCENDANT_DEPTH)?;
        for child in &node.descendant_blocks {
            stack.push((child, depth + 1));
        }
    }
    Ok(())
}

pub fn account_block_rlp_length(block: &AccountBlock) -> Result<usize, NomError> {
    if block.descendant_blocks.is_empty() {
        check_rlp_node(block, 0, MAX_DESCENDANT_DEPTH)?;
        let payload = scalar_fields_rlp_len(block) + 1;
        return Ok(rlp::list_header_len(payload) + payload);
    }
    Ok(BlockRlpPlan::build(block, MAX_DESCENDANT_DEPTH, true)?.total_lens[0])
}

pub fn encode_account_block_into(block: &AccountBlock, out: &mut Vec<u8>) -> Result<(), NomError> {
    if block.descendant_blocks.is_empty() {
        check_rlp_node(block, 0, MAX_DESCENDANT_DEPTH)?;
        let payload = scalar_fields_rlp_len(block) + 1;
        out.reserve(rlp::list_header_len(payload) + payload);
        rlp::encode_list_header(payload, out);
        emit_block_head(block, out);
        out.push(0xc0);
        emit_block_tail(block, out);
        return Ok(());
    }
    let plan = BlockRlpPlan::build(block, MAX_DESCENDANT_DEPTH, true)?;
    out.reserve(plan.total_lens[0]);
    plan.emit(out);
    Ok(())
}

pub fn encode_account_block(block: &AccountBlock) -> Result<Vec<u8>, NomError> {
    let mut out = Vec::new();
    encode_account_block_into(block, &mut out)?;
    Ok(out)
}

pub fn encode_account_blocks(blocks: &[AccountBlock]) -> Result<Vec<u8>, NomError> {
    let mut plans = Vec::with_capacity(blocks.len());
    let mut payload_len = 0usize;
    for blk in blocks {
        let plan = BlockRlpPlan::build(blk, MAX_DESCENDANT_DEPTH, true)?;
        payload_len += plan.total_lens[0];
        plans.push(plan);
    }
    let mut out = Vec::with_capacity(rlp::list_header_len(payload_len) + payload_len);
    rlp::encode_list_header(payload_len, &mut out);
    for plan in &plans {
        plan.emit(&mut out);
    }
    Ok(out)
}

pub fn decode_account_block_with_max_depth(
    buf: &mut &[u8],
    max_depth: usize,
) -> Result<AccountBlock, RlpError> {
    struct DecodeFrame<'a> {
        block: AccountBlock,
        desc_remaining: &'a [u8],
        tail_remaining: &'a [u8],
    }

    fn begin_frame<'a>(input: &mut &'a [u8]) -> Result<DecodeFrame<'a>, RlpError> {
        let mut p = rlp::decode_list_payload(input)?;
        let block = AccountBlock {
            version: rlp::decode_u64(&mut p)?,
            chain_identifier: rlp::decode_u64(&mut p)?,
            block_type: rlp::decode_u64(&mut p)?,
            hash: Hash::rlp_decode(&mut p)?,
            previous_hash: Hash::rlp_decode(&mut p)?,
            height: rlp::decode_u64(&mut p)?,
            momentum_acknowledged: HashHeight::rlp_decode(&mut p)?,
            address: Address::rlp_decode(&mut p)?,
            to_address: Address::rlp_decode(&mut p)?,
            amount: WireInt::from_u256(rlp::decode_u256(&mut p)?),
            token_standard: ZenonTokenStandard::rlp_decode(&mut p)?,
            from_block_hash: Hash::rlp_decode(&mut p)?,
            ..Default::default()
        };
        let desc_remaining = rlp::decode_list_payload(&mut p)?;
        Ok(DecodeFrame {
            block,
            desc_remaining,
            tail_remaining: p,
        })
    }

    fn finish_frame(mut frame: DecodeFrame<'_>) -> Result<AccountBlock, RlpError> {
        let mut t = frame.tail_remaining;
        frame.block.data = rlp::decode_bytes(&mut t)?.to_vec();
        frame.block.fused_plasma = rlp::decode_u64(&mut t)?;
        frame.block.difficulty = rlp::decode_u64(&mut t)?;
        frame.block.nonce = Nonce::rlp_decode(&mut t)?;
        frame.block.base_plasma = rlp::decode_u64(&mut t)?;
        frame.block.total_plasma = rlp::decode_u64(&mut t)?;
        frame.block.changes_hash = Hash::rlp_decode(&mut t)?;
        frame.block.public_key = rlp::decode_bytes(&mut t)?.to_vec();
        frame.block.signature = rlp::decode_bytes(&mut t)?.to_vec();
        if !t.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(frame.block)
    }

    let mut stack = vec![begin_frame(buf)?];
    loop {
        let depth = stack.len();
        let top = stack.last_mut().expect("stack non-empty");
        if !top.desc_remaining.is_empty() {
            if depth > max_depth {
                return Err(RlpError::DepthExceeded);
            }
            let child = begin_frame(&mut top.desc_remaining)?;
            stack.push(child);
        } else {
            let block = finish_frame(stack.pop().expect("stack non-empty"))?;
            if let Some(parent) = stack.last_mut() {
                parent.block.descendant_blocks.push(block);
            } else {
                return Ok(block);
            }
        }
    }
}

pub fn decode_account_block(bytes: &[u8]) -> Result<AccountBlock, NomError> {
    decode_exact_framed(bytes, |s| {
        decode_account_block_with_max_depth(s, MAX_DESCENDANT_DEPTH)
    })
}

pub fn decode_account_blocks(bytes: &[u8]) -> Result<Vec<AccountBlock>, NomError> {
    decode_exact_list(bytes, |s| {
        decode_account_block_with_max_depth(s, MAX_DESCENDANT_DEPTH)
    })
}

impl AccountBlock {
    #[must_use]
    pub fn rlp_encoded_len(&self) -> usize {
        if self.descendant_blocks.is_empty() {
            let payload = scalar_fields_rlp_len(self) + 1;
            return rlp::list_header_len(payload) + payload;
        }
        BlockRlpPlan::build(self, usize::MAX, false)
            .expect("unvalidated plan cannot fail")
            .total_lens[0]
    }

    pub fn encode_rlp(&self) -> Result<Vec<u8>, NomError> {
        encode_account_block(self)
    }

    pub fn try_rlp_length(&self) -> Result<usize, NomError> {
        account_block_rlp_length(self)
    }

    pub fn decode_rlp(bytes: &[u8]) -> Result<Self, NomError> {
        decode_account_block(bytes)
    }
}

// ---------------------------------------------------------------------------
// Momentum: explicit RLP ignoring `rlp:"-"` and trimming `rlp:"optional"`
// ---------------------------------------------------------------------------

impl Momentum {
    fn rlp_payload_length(&self) -> usize {
        let mut len = u64_rlp_len(self.version)
            + u64_rlp_len(self.chain_identifier)
            + self.hash.rlp_encoded_len()
            + self.previous_hash.rlp_encoded_len()
            + u64_rlp_len(self.height)
            + u64_rlp_len(self.timestamp_unix)
            + rlp::bytes_encoded_len(&self.data)
            + self.content.rlp_encoded_len()
            + self.changes_hash.rlp_encoded_len()
            + rlp::bytes_encoded_len(&self.public_key)
            + rlp::bytes_encoded_len(&self.signature);
        if self.next_work_price != 0 {
            len += u64_rlp_len(self.next_fusion_price) + u64_rlp_len(self.next_work_price);
        } else if self.next_fusion_price != 0 {
            len += u64_rlp_len(self.next_fusion_price);
        }
        len
    }

    #[must_use]
    pub fn rlp_encoded_len(&self) -> usize {
        let payload = self.rlp_payload_length();
        rlp::list_header_len(payload) + payload
    }

    pub fn rlp_encode(&self, out: &mut Vec<u8>) {
        rlp::encode_list_header(self.rlp_payload_length(), out);
        rlp::encode_u64(self.version, out);
        rlp::encode_u64(self.chain_identifier, out);
        self.hash.rlp_encode(out);
        self.previous_hash.rlp_encode(out);
        rlp::encode_u64(self.height, out);
        rlp::encode_u64(self.timestamp_unix, out);
        rlp::encode_bytes(&self.data, out);
        self.content.rlp_encode(out);
        self.changes_hash.rlp_encode(out);
        rlp::encode_bytes(&self.public_key, out);
        rlp::encode_bytes(&self.signature, out);
        if self.next_work_price != 0 {
            rlp::encode_u64(self.next_fusion_price, out);
            rlp::encode_u64(self.next_work_price, out);
        } else if self.next_fusion_price != 0 {
            rlp::encode_u64(self.next_fusion_price, out);
        }
    }

    pub fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut p = rlp::decode_list_payload(buf)?;
        let m = Self {
            version: rlp::decode_u64(&mut p)?,
            chain_identifier: rlp::decode_u64(&mut p)?,
            hash: Hash::rlp_decode(&mut p)?,
            previous_hash: Hash::rlp_decode(&mut p)?,
            height: rlp::decode_u64(&mut p)?,
            timestamp_unix: rlp::decode_u64(&mut p)?,
            timestamp: None,
            data: rlp::decode_bytes(&mut p)?.to_vec(),
            content: MomentumContent::rlp_decode(&mut p)?,
            changes_hash: Hash::rlp_decode(&mut p)?,
            public_key: rlp::decode_bytes(&mut p)?.to_vec(),
            signature: rlp::decode_bytes(&mut p)?.to_vec(),
            next_fusion_price: if !p.is_empty() {
                rlp::decode_u64(&mut p)?
            } else {
                0
            },
            next_work_price: if !p.is_empty() {
                rlp::decode_u64(&mut p)?
            } else {
                0
            },
        };
        if !p.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        Ok(m)
    }

    #[must_use]
    pub fn encode_rlp(&self) -> Vec<u8> {
        encode_momentum(self)
    }

    pub fn decode_rlp(bytes: &[u8]) -> Result<Self, NomError> {
        decode_momentum(bytes)
    }
}

#[must_use]
pub fn encode_momentum(m: &Momentum) -> Vec<u8> {
    let mut out = Vec::with_capacity(m.rlp_encoded_len());
    m.rlp_encode(&mut out);
    out
}

pub fn decode_momentum(bytes: &[u8]) -> Result<Momentum, NomError> {
    decode_exact_framed(bytes, Momentum::rlp_decode)
}

// ---------------------------------------------------------------------------
// DetailedMomentum: strict 2-element list [Momentum, [AccountBlock, ...]]
// ---------------------------------------------------------------------------

impl DetailedMomentum {
    #[must_use]
    pub fn rlp_encoded_len(&self) -> usize {
        let blocks_payload: usize = self
            .account_blocks
            .iter()
            .map(AccountBlock::rlp_encoded_len)
            .sum();
        let payload =
            self.momentum.rlp_encoded_len() + rlp::list_header_len(blocks_payload) + blocks_payload;
        rlp::list_header_len(payload) + payload
    }

    pub fn encode_rlp(&self) -> Result<Vec<u8>, NomError> {
        encode_detailed_momentum(self)
    }

    pub fn decode_rlp(bytes: &[u8]) -> Result<Self, NomError> {
        decode_detailed_momentum(bytes)
    }

    pub fn rlp_decode(buf: &mut &[u8]) -> Result<Self, RlpError> {
        let mut payload = rlp::decode_list_payload(buf)?;
        if payload.is_empty() {
            return Err(RlpError::UnexpectedEof);
        }
        let momentum = Momentum::rlp_decode(&mut payload)?;
        if payload.is_empty() {
            return Err(RlpError::UnexpectedEof);
        }
        let mut blocks_payload = rlp::decode_list_payload(&mut payload)?;
        if !payload.is_empty() {
            return Err(RlpError::TrailingBytes);
        }
        let mut account_blocks = Vec::new();
        while !blocks_payload.is_empty() {
            account_blocks.push(decode_account_block_with_max_depth(
                &mut blocks_payload,
                MAX_DESCENDANT_DEPTH,
            )?);
        }
        Ok(Self {
            momentum,
            account_blocks,
        })
    }
}

pub fn encode_detailed_momentum(dm: &DetailedMomentum) -> Result<Vec<u8>, NomError> {
    let mut block_plans = Vec::with_capacity(dm.account_blocks.len());
    let mut blocks_payload = 0usize;
    for blk in &dm.account_blocks {
        let plan = BlockRlpPlan::build(blk, MAX_DESCENDANT_DEPTH, true)?;
        blocks_payload += plan.total_lens[0];
        block_plans.push(plan);
    }
    let payload =
        dm.momentum.rlp_encoded_len() + rlp::list_header_len(blocks_payload) + blocks_payload;
    let mut out = Vec::with_capacity(rlp::list_header_len(payload) + payload);
    rlp::encode_list_header(payload, &mut out);
    dm.momentum.rlp_encode(&mut out);
    rlp::encode_list_header(blocks_payload, &mut out);
    for plan in &block_plans {
        plan.emit(&mut out);
    }
    Ok(out)
}

pub fn encode_detailed_momentums(items: &[DetailedMomentum]) -> Result<Vec<u8>, NomError> {
    let mut encoded = Vec::with_capacity(items.len());
    let mut payload_len = 0usize;
    for dm in items {
        let raw = encode_detailed_momentum(dm)?;
        payload_len += raw.len();
        encoded.push(raw);
    }
    let mut out = Vec::with_capacity(rlp::list_header_len(payload_len) + payload_len);
    rlp::encode_list_header(payload_len, &mut out);
    for raw in &encoded {
        out.extend_from_slice(raw);
    }
    Ok(out)
}

pub fn decode_detailed_momentum(bytes: &[u8]) -> Result<DetailedMomentum, NomError> {
    decode_exact_framed(bytes, DetailedMomentum::rlp_decode)
}

pub fn decode_detailed_momentums(bytes: &[u8]) -> Result<Vec<DetailedMomentum>, NomError> {
    decode_exact_list(bytes, DetailedMomentum::rlp_decode)
}
