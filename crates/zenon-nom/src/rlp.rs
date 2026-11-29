//! Stack-safe, Go-exact RLP codecs for `Nonce`, `AccountBlock`, `MomentumContent`,
//! `Momentum`, and `DetailedMomentum`.
//!
//! Matches `github.com/ethereum/go-ethereum/rlp` byte-for-byte (`PORTING.md` §2.1b):
//! - [`Nonce`]: 1-element list wrapping an 8-byte string (`[[8 bytes]]`, 10 bytes total).
//! - [`AccountBlock`]: iterative (O(1) call stack) encode & decode up to
//!   [`MAX_DESCENDANT_DEPTH`] (`10_000`), minimal unsigned big-endian `amount` (`0x80` for 0),
//!   rejecting negative `amount` on encode and non-canonical leading zeros on decode.
//! - [`Momentum`]: omits `rlp:"-"` cached fields (`timestamp`, `producer`) and trims trailing
//!   zeros on `rlp:"optional"` fields (`next_fusion_price`, `next_work_price`).
//! - [`DetailedMomentum`]: strict 2-element list `[Momentum, [AccountBlock, ...]]` rejecting
//!   nil / empty / incomplete encodings (`protocol/handler_decode_test.go`).

use std::ops::Range;

use alloy_rlp::{BufMut, Decodable, Encodable, Header};
use num_bigint::{BigInt, Sign};
use zenon_common::bytes::big_int_to_minimal_bytes;
use zenon_common::types::{AccountHeader, Address, Hash, HashHeight, ZenonTokenStandard};

use crate::account_block::{
    AccountBlock, DescendantBlocks, Nonce, MAX_DESCENDANT_DEPTH, NONCE_SIZE,
};
use crate::content::MomentumContent;
use crate::error::NomError;
use crate::momentum::{DetailedMomentum, Momentum};

// ---------------------------------------------------------------------------
// Low-level RLP helpers
// ---------------------------------------------------------------------------

#[inline]
fn list_header_len(payload_length: usize) -> usize {
    Header {
        list: true,
        payload_length,
    }
    .length()
}

fn decode_rlp_bytes(buf: &mut &[u8]) -> alloy_rlp::Result<Vec<u8>> {
    let header = Header::decode(buf)?;
    if header.list {
        return Err(alloy_rlp::Error::UnexpectedList);
    }
    let slice = buf
        .get(..header.payload_length)
        .ok_or(alloy_rlp::Error::InputTooShort)?;
    *buf = &buf[header.payload_length..];
    Ok(slice.to_vec())
}

fn encode_rlp_bigint_unsigned(amount: &BigInt, out: &mut dyn BufMut) {
    let minimal = big_int_to_minimal_bytes(amount);
    minimal.as_slice().encode(out);
}

fn rlp_bigint_unsigned_len(amount: &BigInt) -> usize {
    let minimal = big_int_to_minimal_bytes(amount);
    minimal.as_slice().length()
}

fn decode_rlp_bigint_unsigned(buf: &mut &[u8]) -> alloy_rlp::Result<BigInt> {
    let header = Header::decode(buf)?;
    if header.list {
        return Err(alloy_rlp::Error::UnexpectedList);
    }
    let slice = buf
        .get(..header.payload_length)
        .ok_or(alloy_rlp::Error::InputTooShort)?;
    *buf = &buf[header.payload_length..];
    // Canonical RLP integer rule: zero must be empty string (0x80), and no leading zero byte.
    if slice.first() == Some(&0) {
        return Err(alloy_rlp::Error::LeadingZero);
    }
    if slice.is_empty() {
        Ok(BigInt::ZERO)
    } else {
        Ok(BigInt::from_bytes_be(Sign::Plus, slice))
    }
}

// ---------------------------------------------------------------------------
// Nonce: 1-element list wrapping an 8-byte string (`[[8 bytes]]`)
// ---------------------------------------------------------------------------

impl Encodable for Nonce {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_len = self.data.as_slice().length(); // 1 (0x88) + 8 = 9
        Header {
            list: true,
            payload_length: payload_len,
        }
        .encode(out);
        self.data.as_slice().encode(out);
    }

    fn length(&self) -> usize {
        // 0xc9 (1B) + 0x88 (1B) + 8B = 10B
        1 + 1 + NONCE_SIZE
    }
}

impl Decodable for Nonce {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let header = Header::decode(buf)?;
        if !header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let mut payload = buf
            .get(..header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        *buf = &buf[header.payload_length..];

        let data: [u8; NONCE_SIZE] = Decodable::decode(&mut payload)?;
        if !payload.is_empty() {
            return Err(alloy_rlp::Error::ListLengthMismatch {
                expected: header.payload_length - payload.len(),
                got: header.payload_length,
            });
        }
        Ok(Self { data })
    }
}

// ---------------------------------------------------------------------------
// MomentumContent: RLP list of AccountHeader
// ---------------------------------------------------------------------------

impl Encodable for MomentumContent {
    fn encode(&self, out: &mut dyn BufMut) {
        self.0.encode(out);
    }

    fn length(&self) -> usize {
        self.0.length()
    }
}

impl Decodable for MomentumContent {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let headers = Vec::<AccountHeader>::decode(buf)?;
        Ok(Self(headers))
    }
}

// ---------------------------------------------------------------------------
// AccountBlock: Iterative (heap-stack) RLP encode & decode
// ---------------------------------------------------------------------------

struct AccountBlockRlpPlan<'a> {
    nodes: Vec<&'a AccountBlock>,
    child_ranges: Vec<Range<usize>>,
    block_payload_lens: Vec<usize>,
    desc_payload_lens: Vec<usize>,
    total_lens: Vec<usize>,
}

impl<'a> AccountBlockRlpPlan<'a> {
    fn build(root: &'a AccountBlock, max_depth: usize) -> Result<Self, NomError> {
        // Pass 1: BFS flatten so every child index > parent index, validating unsigned amount
        // and nesting depth along the way.
        let mut nodes: Vec<&'a AccountBlock> = vec![root];
        let mut depths: Vec<usize> = vec![0];
        let mut child_ranges: Vec<Range<usize>> = Vec::new();

        let mut i = 0;
        while i < nodes.len() {
            let node = nodes[i];
            let depth = depths[i];
            if node.amount.sign() == Sign::Minus {
                return Err(NomError::RlpNegativeAmount);
            }
            if !node.descendant_blocks.is_empty() && depth + 1 > max_depth {
                return Err(NomError::DescendantDepthExceeded { max: max_depth });
            }
            let start = nodes.len();
            for child in &node.descendant_blocks {
                nodes.push(child);
                depths.push(depth + 1);
            }
            child_ranges.push(start..nodes.len());
            i += 1;
        }

        // Pass 2: Bottom-up size calculation (reverse BFS order guarantees children before parents).
        let n = nodes.len();
        let mut desc_payload_lens = vec![0usize; n];
        let mut block_payload_lens = vec![0usize; n];
        let mut total_lens = vec![0usize; n];

        for idx in (0..n).rev() {
            let node = nodes[idx];
            let mut desc_payload = 0usize;
            for c in child_ranges[idx].clone() {
                desc_payload += total_lens[c];
            }
            desc_payload_lens[idx] = desc_payload;
            let desc_list_total = list_header_len(desc_payload) + desc_payload;

            let scalar_fields_len = node.version.length()
                + node.chain_identifier.length()
                + node.block_type.length()
                + node.hash.length()
                + node.previous_hash.length()
                + node.height.length()
                + node.momentum_acknowledged.length()
                + node.address.length()
                + node.to_address.length()
                + rlp_bigint_unsigned_len(&node.amount)
                + node.token_standard.length()
                + node.from_block_hash.length()
                + node.data.as_slice().length()
                + node.fused_plasma.length()
                + node.difficulty.length()
                + node.nonce.length()
                + node.base_plasma.length()
                + node.total_plasma.length()
                + node.changes_hash.length()
                + node.public_key.as_slice().length()
                + node.signature.as_slice().length();

            let block_payload = scalar_fields_len + desc_list_total;
            block_payload_lens[idx] = block_payload;
            total_lens[idx] = list_header_len(block_payload) + block_payload;
        }

        Ok(Self {
            nodes,
            child_ranges,
            block_payload_lens,
            desc_payload_lens,
            total_lens,
        })
    }

    #[inline]
    fn root_total_len(&self) -> usize {
        self.total_lens[0]
    }

    fn emit(&self, out: &mut dyn BufMut) {
        enum WriteStep {
            BlockHead(usize),
            BlockTail(usize),
        }

        let mut stack = vec![WriteStep::BlockHead(0)];
        while let Some(step) = stack.pop() {
            match step {
                WriteStep::BlockHead(idx) => {
                    let node = self.nodes[idx];
                    Header {
                        list: true,
                        payload_length: self.block_payload_lens[idx],
                    }
                    .encode(out);
                    node.version.encode(out);
                    node.chain_identifier.encode(out);
                    node.block_type.encode(out);
                    node.hash.encode(out);
                    node.previous_hash.encode(out);
                    node.height.encode(out);
                    node.momentum_acknowledged.encode(out);
                    node.address.encode(out);
                    node.to_address.encode(out);
                    encode_rlp_bigint_unsigned(&node.amount, out);
                    node.token_standard.encode(out);
                    node.from_block_hash.encode(out);
                    Header {
                        list: true,
                        payload_length: self.desc_payload_lens[idx],
                    }
                    .encode(out);

                    stack.push(WriteStep::BlockTail(idx));
                    for c in self.child_ranges[idx].clone().rev() {
                        stack.push(WriteStep::BlockHead(c));
                    }
                }
                WriteStep::BlockTail(idx) => {
                    let node = self.nodes[idx];
                    node.data.as_slice().encode(out);
                    node.fused_plasma.encode(out);
                    node.difficulty.encode(out);
                    node.nonce.encode(out);
                    node.base_plasma.encode(out);
                    node.total_plasma.encode(out);
                    node.changes_hash.encode(out);
                    node.public_key.as_slice().encode(out);
                    node.signature.as_slice().encode(out);
                }
            }
        }
    }
}

/// Validates that an [`AccountBlock`] tree can be encoded to RLP (no negative `amount` and
/// nesting depth `<= MAX_DESCENDANT_DEPTH`).
pub fn validate_account_block_rlp(block: &AccountBlock) -> Result<(), NomError> {
    let mut stack = vec![(block, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        if node.amount.sign() == Sign::Minus {
            return Err(NomError::RlpNegativeAmount);
        }
        if !node.descendant_blocks.is_empty() && depth + 1 > MAX_DESCENDANT_DEPTH {
            return Err(NomError::DescendantDepthExceeded {
                max: MAX_DESCENDANT_DEPTH,
            });
        }
        for child in &node.descendant_blocks {
            stack.push((child, depth + 1));
        }
    }
    Ok(())
}

/// Fallibly computes the exact RLP byte length of an [`AccountBlock`] iteratively.
pub fn account_block_rlp_length(block: &AccountBlock) -> Result<usize, NomError> {
    let plan = AccountBlockRlpPlan::build(block, MAX_DESCENDANT_DEPTH)?;
    Ok(plan.root_total_len())
}

/// Fallibly encodes an [`AccountBlock`] to RLP bytes iteratively.
///
/// Rejects negative `amount` (`NomError::RlpNegativeAmount`) and nesting deeper than
/// [`MAX_DESCENDANT_DEPTH`] (`10_000`).
pub fn encode_account_block(block: &AccountBlock) -> Result<Vec<u8>, NomError> {
    let plan = AccountBlockRlpPlan::build(block, MAX_DESCENDANT_DEPTH)?;
    let mut out = Vec::with_capacity(plan.root_total_len());
    plan.emit(&mut out);
    Ok(out)
}

/// Fallibly encodes an [`AccountBlock`] into `out` iteratively.
pub fn encode_account_block_into(
    block: &AccountBlock,
    out: &mut dyn BufMut,
) -> Result<(), NomError> {
    let plan = AccountBlockRlpPlan::build(block, MAX_DESCENDANT_DEPTH)?;
    plan.emit(out);
    Ok(())
}

/// Fallibly encodes a slice of [`AccountBlock`]s as an RLP list (matching `TxMsg`).
pub fn encode_account_blocks(blocks: &[AccountBlock]) -> Result<Vec<u8>, NomError> {
    let mut plans = Vec::with_capacity(blocks.len());
    let mut payload_len = 0usize;
    for blk in blocks {
        let plan = AccountBlockRlpPlan::build(blk, MAX_DESCENDANT_DEPTH)?;
        payload_len += plan.root_total_len();
        plans.push(plan);
    }
    let mut out = Vec::with_capacity(list_header_len(payload_len) + payload_len);
    Header {
        list: true,
        payload_length: payload_len,
    }
    .encode(&mut out);
    for plan in &plans {
        plan.emit(&mut out);
    }
    Ok(out)
}

/// Iteratively decodes a single [`AccountBlock`] from `buf`, enforcing `max_depth` on
/// descendant nesting with O(1) Rust call stack.
pub fn decode_account_block_with_max_depth(
    buf: &mut &[u8],
    max_depth: usize,
) -> alloy_rlp::Result<AccountBlock> {
    struct DecodeFrame<'a> {
        version: u64,
        chain_identifier: u64,
        block_type: u64,
        hash: Hash,
        previous_hash: Hash,
        height: u64,
        momentum_acknowledged: HashHeight,
        address: Address,
        to_address: Address,
        amount: BigInt,
        token_standard: ZenonTokenStandard,
        from_block_hash: Hash,
        desc_remaining: &'a [u8],
        descendants: Vec<AccountBlock>,
        tail_remaining: &'a [u8],
        total_payload_len: usize,
    }

    fn begin_frame<'a>(input: &mut &'a [u8]) -> alloy_rlp::Result<DecodeFrame<'a>> {
        let header = Header::decode(input)?;
        if !header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let mut payload = input
            .get(..header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        *input = &input[header.payload_length..];

        let version = u64::decode(&mut payload)?;
        let chain_identifier = u64::decode(&mut payload)?;
        let block_type = u64::decode(&mut payload)?;
        let hash = Hash::decode(&mut payload)?;
        let previous_hash = Hash::decode(&mut payload)?;
        let height = u64::decode(&mut payload)?;
        let momentum_acknowledged = HashHeight::decode(&mut payload)?;
        let address = Address::decode(&mut payload)?;
        let to_address = Address::decode(&mut payload)?;
        let amount = decode_rlp_bigint_unsigned(&mut payload)?;
        let token_standard = ZenonTokenStandard::decode(&mut payload)?;
        let from_block_hash = Hash::decode(&mut payload)?;

        let desc_header = Header::decode(&mut payload)?;
        if !desc_header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let desc_remaining = payload
            .get(..desc_header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        let tail_remaining = &payload[desc_header.payload_length..];

        Ok(DecodeFrame {
            version,
            chain_identifier,
            block_type,
            hash,
            previous_hash,
            height,
            momentum_acknowledged,
            address,
            to_address,
            amount,
            token_standard,
            from_block_hash,
            desc_remaining,
            descendants: Vec::new(),
            tail_remaining,
            total_payload_len: header.payload_length,
        })
    }

    fn finish_frame(frame: DecodeFrame<'_>) -> alloy_rlp::Result<AccountBlock> {
        let mut tail = frame.tail_remaining;
        let data = decode_rlp_bytes(&mut tail)?;
        let fused_plasma = u64::decode(&mut tail)?;
        let difficulty = u64::decode(&mut tail)?;
        let nonce = Nonce::decode(&mut tail)?;
        let base_plasma = u64::decode(&mut tail)?;
        let total_plasma = u64::decode(&mut tail)?;
        let changes_hash = Hash::decode(&mut tail)?;
        let public_key = decode_rlp_bytes(&mut tail)?;
        let signature = decode_rlp_bytes(&mut tail)?;

        if !tail.is_empty() {
            return Err(alloy_rlp::Error::ListLengthMismatch {
                expected: frame.total_payload_len - tail.len(),
                got: frame.total_payload_len,
            });
        }

        Ok(AccountBlock {
            version: frame.version,
            chain_identifier: frame.chain_identifier,
            block_type: frame.block_type,
            hash: frame.hash,
            previous_hash: frame.previous_hash,
            height: frame.height,
            momentum_acknowledged: frame.momentum_acknowledged,
            address: frame.address,
            to_address: frame.to_address,
            amount: frame.amount,
            token_standard: frame.token_standard,
            from_block_hash: frame.from_block_hash,
            descendant_blocks: DescendantBlocks(frame.descendants),
            data,
            fused_plasma,
            difficulty,
            nonce,
            base_plasma,
            total_plasma,
            changes_hash,
            public_key,
            signature,
        })
    }

    let mut stack = vec![begin_frame(buf)?];
    loop {
        let current_depth = stack.len();
        let top = stack.last_mut().unwrap();
        if !top.desc_remaining.is_empty() {
            if current_depth > max_depth {
                return Err(alloy_rlp::Error::Custom(
                    "descendant blocks nested deeper than max depth",
                ));
            }
            let child = begin_frame(&mut top.desc_remaining)?;
            stack.push(child);
        } else {
            let frame = stack.pop().unwrap();
            let block = finish_frame(frame)?;
            if let Some(parent) = stack.last_mut() {
                parent.descendants.push(block);
            } else {
                return Ok(block);
            }
        }
    }
}

/// Decodes an exact RLP-encoded [`AccountBlock`] iteratively (rejecting trailing bytes).
pub fn decode_account_block(bytes: &[u8]) -> Result<AccountBlock, NomError> {
    let mut slice = bytes;
    let block = decode_account_block_with_max_depth(&mut slice, MAX_DESCENDANT_DEPTH)
        .map_err(|e| NomError::RlpDecode(e.to_string()))?;
    if !slice.is_empty() {
        return Err(NomError::RlpDecode(
            alloy_rlp::Error::UnexpectedLength.to_string(),
        ));
    }
    Ok(block)
}

/// Decodes an exact RLP list of [`AccountBlock`]s (matching `TxMsg`).
pub fn decode_account_blocks(bytes: &[u8]) -> Result<Vec<AccountBlock>, NomError> {
    alloy_rlp::decode_exact::<Vec<AccountBlock>>(bytes)
        .map_err(|e| NomError::RlpDecode(e.to_string()))
}

// Note: `AccountBlock` intentionally does NOT implement infallible `alloy_rlp::Encodable`
// because encoding can fail on negative `Amount` or depth > `MAX_DESCENDANT_DEPTH`.
// Callers must use fallible `encode_account_block` / `AccountBlock::encode_rlp`.

impl Decodable for AccountBlock {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        decode_account_block_with_max_depth(buf, MAX_DESCENDANT_DEPTH)
    }
}

impl AccountBlock {
    /// Fallibly encodes this block to RLP bytes iteratively.
    pub fn encode_rlp(&self) -> Result<Vec<u8>, NomError> {
        encode_account_block(self)
    }

    /// Fallibly computes the exact RLP byte length of this block iteratively.
    pub fn try_rlp_length(&self) -> Result<usize, NomError> {
        account_block_rlp_length(self)
    }

    /// Decodes an exact RLP byte slice into an `AccountBlock` iteratively.
    pub fn decode_rlp(bytes: &[u8]) -> Result<Self, NomError> {
        decode_account_block(bytes)
    }
}

// ---------------------------------------------------------------------------
// Momentum: explicit RLP ignoring `rlp:"-"` and trimming `rlp:"optional"`
// ---------------------------------------------------------------------------

impl Momentum {
    fn rlp_payload_length(&self) -> usize {
        let mut len = self.version.length()
            + self.chain_identifier.length()
            + self.hash.length()
            + self.previous_hash.length()
            + self.height.length()
            + self.timestamp_unix.length()
            + self.data.as_slice().length()
            + self.content.length()
            + self.changes_hash.length()
            + self.public_key.as_slice().length()
            + self.signature.as_slice().length();

        if self.next_work_price != 0 {
            len += self.next_fusion_price.length() + self.next_work_price.length();
        } else if self.next_fusion_price != 0 {
            len += self.next_fusion_price.length();
        }
        len
    }

    /// Encodes this momentum to RLP bytes.
    pub fn encode_rlp(&self) -> Vec<u8> {
        encode_momentum(self)
    }

    /// Decodes an exact RLP byte slice into a `Momentum`.
    pub fn decode_rlp(bytes: &[u8]) -> Result<Self, NomError> {
        decode_momentum(bytes)
    }
}

impl Encodable for Momentum {
    fn encode(&self, out: &mut dyn BufMut) {
        let payload_length = self.rlp_payload_length();
        Header {
            list: true,
            payload_length,
        }
        .encode(out);

        self.version.encode(out);
        self.chain_identifier.encode(out);
        self.hash.encode(out);
        self.previous_hash.encode(out);
        self.height.encode(out);
        self.timestamp_unix.encode(out);
        self.data.as_slice().encode(out);
        self.content.encode(out);
        self.changes_hash.encode(out);
        self.public_key.as_slice().encode(out);
        self.signature.as_slice().encode(out);

        // `rlp:"optional"` trailing zero trimming matching go-ethereum/rlp:
        if self.next_work_price != 0 {
            self.next_fusion_price.encode(out);
            self.next_work_price.encode(out);
        } else if self.next_fusion_price != 0 {
            self.next_fusion_price.encode(out);
        }
    }

    fn length(&self) -> usize {
        let payload_length = self.rlp_payload_length();
        list_header_len(payload_length) + payload_length
    }
}

impl Decodable for Momentum {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let header = Header::decode(buf)?;
        if !header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let mut payload = buf
            .get(..header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        *buf = &buf[header.payload_length..];

        let version = u64::decode(&mut payload)?;
        let chain_identifier = u64::decode(&mut payload)?;
        let hash = Hash::decode(&mut payload)?;
        let previous_hash = Hash::decode(&mut payload)?;
        let height = u64::decode(&mut payload)?;
        let timestamp_unix = u64::decode(&mut payload)?;
        let data = decode_rlp_bytes(&mut payload)?;
        let content = MomentumContent::decode(&mut payload)?;
        let changes_hash = Hash::decode(&mut payload)?;
        let public_key = decode_rlp_bytes(&mut payload)?;
        let signature = decode_rlp_bytes(&mut payload)?;

        let next_fusion_price = if !payload.is_empty() {
            u64::decode(&mut payload)?
        } else {
            0
        };
        let next_work_price = if !payload.is_empty() {
            u64::decode(&mut payload)?
        } else {
            0
        };

        if !payload.is_empty() {
            return Err(alloy_rlp::Error::ListLengthMismatch {
                expected: header.payload_length - payload.len(),
                got: header.payload_length,
            });
        }

        let mut m = Momentum {
            version,
            chain_identifier,
            hash,
            previous_hash,
            height,
            timestamp_unix,
            timestamp: None,
            data,
            content,
            changes_hash,
            public_key,
            signature,
            next_fusion_price,
            next_work_price,
        };
        // Keep cached timestamp/producer unpopulated after RLP decode matching Go `rlp.DecodeBytes`,
        // which skips `rlp:"-"` fields; `timestamp_time()` and `producer()` remain immediately usable.
        let _ = &mut m;
        Ok(m)
    }
}

/// Encodes a [`Momentum`] to RLP bytes.
pub fn encode_momentum(m: &Momentum) -> Vec<u8> {
    alloy_rlp::encode(m)
}

/// Decodes an exact RLP byte slice into a [`Momentum`].
pub fn decode_momentum(bytes: &[u8]) -> Result<Momentum, NomError> {
    alloy_rlp::decode_exact::<Momentum>(bytes).map_err(|e| NomError::RlpDecode(e.to_string()))
}

// ---------------------------------------------------------------------------
// DetailedMomentum: strict 2-element list [Momentum, [AccountBlock, ...]]
// ---------------------------------------------------------------------------

impl DetailedMomentum {
    /// Fallibly encodes this `DetailedMomentum` to RLP bytes iteratively.
    pub fn encode_rlp(&self) -> Result<Vec<u8>, NomError> {
        encode_detailed_momentum(self)
    }

    /// Decodes an exact RLP byte slice into a `DetailedMomentum`.
    pub fn decode_rlp(bytes: &[u8]) -> Result<Self, NomError> {
        decode_detailed_momentum(bytes)
    }
}

/// Fallibly encodes a [`DetailedMomentum`] as RLP `[Momentum, [AccountBlock, ...]]`.
pub fn encode_detailed_momentum(dm: &DetailedMomentum) -> Result<Vec<u8>, NomError> {
    let mut block_plans = Vec::with_capacity(dm.account_blocks.len());
    let mut blocks_payload_len = 0usize;
    for blk in &dm.account_blocks {
        let plan = AccountBlockRlpPlan::build(blk, MAX_DESCENDANT_DEPTH)?;
        blocks_payload_len += plan.root_total_len();
        block_plans.push(plan);
    }
    let blocks_total_len = list_header_len(blocks_payload_len) + blocks_payload_len;
    let payload_len = dm.momentum.length() + blocks_total_len;

    let mut out = Vec::with_capacity(list_header_len(payload_len) + payload_len);
    Header {
        list: true,
        payload_length: payload_len,
    }
    .encode(&mut out);
    dm.momentum.encode(&mut out);
    Header {
        list: true,
        payload_length: blocks_payload_len,
    }
    .encode(&mut out);
    for plan in &block_plans {
        plan.emit(&mut out);
    }
    Ok(out)
}

/// Fallibly encodes a slice of [`DetailedMomentum`] items as an RLP list (matching `BlocksMsg`).
pub fn encode_detailed_momentums(items: &[DetailedMomentum]) -> Result<Vec<u8>, NomError> {
    let mut encoded_items = Vec::with_capacity(items.len());
    let mut payload_len = 0usize;
    for dm in items {
        let raw = encode_detailed_momentum(dm)?;
        payload_len += raw.len();
        encoded_items.push(raw);
    }
    let mut out = Vec::with_capacity(list_header_len(payload_len) + payload_len);
    Header {
        list: true,
        payload_length: payload_len,
    }
    .encode(&mut out);
    for raw in &encoded_items {
        out.extend_from_slice(raw);
    }
    Ok(out)
}

/// Decodes an exact RLP-encoded [`DetailedMomentum`], strictly rejecting nil/empty/incomplete
/// payloads.
pub fn decode_detailed_momentum(bytes: &[u8]) -> Result<DetailedMomentum, NomError> {
    alloy_rlp::decode_exact::<DetailedMomentum>(bytes)
        .map_err(|e| NomError::RlpDecode(e.to_string()))
}

/// Decodes an exact RLP list of [`DetailedMomentum`] items (matching `BlocksMsg`).
pub fn decode_detailed_momentums(bytes: &[u8]) -> Result<Vec<DetailedMomentum>, NomError> {
    alloy_rlp::decode_exact::<Vec<DetailedMomentum>>(bytes)
        .map_err(|e| NomError::RlpDecode(e.to_string()))
}

// Note: `DetailedMomentum` intentionally does NOT implement infallible `alloy_rlp::Encodable`
// because encoding contained `AccountBlock`s can fail on negative `Amount` or depth overflow.
// Callers must use fallible `encode_detailed_momentum` / `DetailedMomentum::encode_rlp`.

impl Decodable for DetailedMomentum {
    fn decode(buf: &mut &[u8]) -> alloy_rlp::Result<Self> {
        let header = Header::decode(buf)?;
        if !header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let mut payload = buf
            .get(..header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        *buf = &buf[header.payload_length..];

        if payload.is_empty() {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let momentum = Momentum::decode(&mut payload)?;

        if payload.is_empty() {
            return Err(alloy_rlp::Error::InputTooShort);
        }
        let blocks_header = Header::decode(&mut payload)?;
        if !blocks_header.list {
            return Err(alloy_rlp::Error::UnexpectedString);
        }
        let mut blocks_payload = payload
            .get(..blocks_header.payload_length)
            .ok_or(alloy_rlp::Error::InputTooShort)?;
        payload = &payload[blocks_header.payload_length..];

        if !payload.is_empty() {
            return Err(alloy_rlp::Error::ListLengthMismatch {
                expected: header.payload_length - payload.len(),
                got: header.payload_length,
            });
        }

        let mut account_blocks = Vec::new();
        while !blocks_payload.is_empty() {
            account_blocks.push(AccountBlock::decode(&mut blocks_payload)?);
        }

        Ok(DetailedMomentum {
            momentum,
            account_blocks,
        })
    }
}
