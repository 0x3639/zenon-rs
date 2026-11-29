//! `AccountBlock`, `Nonce`, `AccountBlockTransaction`, and `AccountBlockMarshal`.
//!
//! 1:1 port of Go `chain/nom/account_block.go` with iterative (stack-safe) tree operations
//! supporting up to [`MAX_DESCENDANT_DEPTH`] (`10_000`) levels without thread-stack overflow.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::str::FromStr;
use std::sync::Arc;

use num_bigint::BigInt;
use prost::encoding::{encode_varint, encoded_len_varint};
use prost::Message;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeSeq, SerializeStruct};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_common::bytes::{
    big_int_to_bytes, bytes_to_big_int, join_bytes, string_to_big_int, uint64_to_bytes,
};
use zenon_common::crypto::ed25519_verify;
use zenon_common::db::{Commit, DbError, Patch, Transaction};
use zenon_common::types::{
    de_proto_address, de_proto_hash, de_proto_hash_height, pub_key_to_address, AccountHeader,
    Address, Hash, HashHeight, ZenonTokenStandard, HASH_SIZE,
};

use crate::error::{DescendantError, NomError};
use crate::json::{
    go_json_key_eq, parse_account_block_marshal_json, serialize_account_block_marshal_json,
    serialize_bytes_as_b64_string, serialize_bytes_as_nullable_b64, MergeGoJsonBytes,
};
use crate::proto::AccountBlockProto;

/// Reserved for the blocks that seed account state in the genesis momentum.
pub const BLOCK_TYPE_GENESIS_RECEIVE: u64 = 1;
/// User-signed send block.
pub const BLOCK_TYPE_USER_SEND: u64 = 2;
/// User-signed receive block.
pub const BLOCK_TYPE_USER_RECEIVE: u64 = 3;
/// Embedded-contract send block (unsigned, spawned as a descendant of a contract receive).
pub const BLOCK_TYPE_CONTRACT_SEND: u64 = 4;
/// Embedded-contract receive block (unsigned).
pub const BLOCK_TYPE_CONTRACT_RECEIVE: u64 = 5;

/// Byte length of a [`Nonce`].
pub const NONCE_SIZE: usize = 8;

/// Maximum levels of descendant blocks allowed below the root block (`protowire.DefaultRecursionLimit`).
pub const MAX_DESCENDANT_DEPTH: usize = 10_000;

/// Longest decimal string accepted for `amount` in JSON: length of `2^255 - 1` (`77` digits).
pub const MAX_AMOUNT_DIGITS: usize = 77;

/// Maximum descendant nesting depth permitted through recursive `serde::Serialize` and
/// `serde::Deserialize` before returning a clean `serde` error rather than overflowing the
/// Rust call stack. Trees deeper than this should use iterative [`AccountBlock::marshal_json`]
/// / [`AccountBlock::unmarshal_json`].
pub const MAX_SERDE_RECURSION_DEPTH: usize = 64;

/// Reports whether `block_type` is a send type (`BlockTypeUserSend` or `BlockTypeContractSend`).
#[inline]
pub const fn is_send_block(block_type: u64) -> bool {
    block_type == BLOCK_TYPE_USER_SEND || block_type == BLOCK_TYPE_CONTRACT_SEND
}

/// Reports whether `block_type` is a receive type
/// (`BlockTypeUserReceive`, `BlockTypeContractReceive`, or `BlockTypeGenesisReceive`).
#[inline]
pub const fn is_receive_block(block_type: u64) -> bool {
    block_type == BLOCK_TYPE_USER_RECEIVE
        || block_type == BLOCK_TYPE_CONTRACT_RECEIVE
        || block_type == BLOCK_TYPE_GENESIS_RECEIVE
}

/// 8-byte proof-of-work nonce of an [`AccountBlock`].
///
/// - Text/JSON: 16 lowercase hex characters.
/// - Protobuf: raw 8 bytes (tag 18).
/// - RLP: 1-element list wrapping an 8-byte string (`[[8 bytes]]`), matching Go's
///   `type Nonce struct { Data [8]byte }`.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nonce {
    pub data: [u8; NONCE_SIZE],
}

impl Nonce {
    /// All-zero 8-byte nonce.
    pub const ZERO: Self = Self {
        data: [0u8; NONCE_SIZE],
    };

    /// Creates a `Nonce` from raw 8 bytes.
    pub const fn new(data: [u8; NONCE_SIZE]) -> Self {
        Self { data }
    }

    /// Returns an independent copy of this nonce (`Nonce.Copy`).
    #[inline]
    pub const fn copy(&self) -> Self {
        *self
    }

    /// Encodes the nonce as 16 lowercase hexadecimal characters (`Nonce.MarshalText`).
    pub fn marshal_text(&self) -> String {
        hex::encode(self.data)
    }

    /// Decodes a 16-character hex string into `self`, leaving `self` unchanged on error
    /// (`Nonce.UnmarshalText`).
    pub fn unmarshal_text(&mut self, input: &str) -> Result<(), NomError> {
        let bytes = hex::decode(input).map_err(|e| NomError::NonceHexDecode(e.to_string()))?;
        if bytes.len() != NONCE_SIZE {
            return Err(NomError::InvalidNonceTextLength);
        }
        self.data.copy_from_slice(&bytes);
        Ok(())
    }

    /// Parses a 16-character hex string into a [`Nonce`].
    pub fn from_hex(input: &str) -> Result<Self, NomError> {
        let mut n = Self::ZERO;
        n.unmarshal_text(input)?;
        Ok(n)
    }

    /// Returns the raw 8 nonce bytes (`Nonce.Serialize`).
    #[inline]
    pub fn serialize(&self) -> &[u8] {
        &self.data
    }

    /// Reverses [`Nonce::serialize`], rejecting any length other than 8 bytes
    /// (`nom.DeSerializeNonce`).
    pub fn deserialize(bytes: &[u8]) -> Result<Self, NomError> {
        de_serialize_nonce(bytes)
    }
}

/// Decodes a [`Nonce`] from exactly 8 raw bytes (`nom.DeSerializeNonce`).
pub fn de_serialize_nonce(bytes: &[u8]) -> Result<Nonce, NomError> {
    if bytes.len() != NONCE_SIZE {
        return Err(NomError::InvalidNonceBytesLength { got: bytes.len() });
    }
    let mut data = [0u8; NONCE_SIZE];
    data.copy_from_slice(bytes);
    Ok(Nonce { data })
}

impl fmt::Display for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.marshal_text())
    }
}

impl fmt::Debug for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Nonce {
    type Err = NomError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_hex(s)
    }
}

impl From<[u8; NONCE_SIZE]> for Nonce {
    fn from(data: [u8; NONCE_SIZE]) -> Self {
        Self { data }
    }
}

impl AsRef<[u8]> for Nonce {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Serialize for Nonce {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.marshal_text())
    }
}

impl<'de> Deserialize<'de> for Nonce {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Option::<String>::deserialize(deserializer)? {
            None => Ok(Self::ZERO),
            Some(s) => Self::from_hex(&s).map_err(serde::de::Error::custom),
        }
    }
}

/// Stack-safe container for an [`AccountBlock`]'s descendant blocks (`Vec<AccountBlock>`).
///
/// Implements iterative [`Drop`] so dropping trees nested up to [`MAX_DESCENDANT_DEPTH`]
/// (`10_000`) uses O(1) Rust call stack, while keeping [`AccountBlock`] itself free of a
/// direct `Drop` impl so struct update syntax (`AccountBlock { ..Default::default() }`) works
/// everywhere. Derefs transparently to `Vec<AccountBlock>`.
#[derive(Default)]
pub struct DescendantBlocks(pub Vec<AccountBlock>);

impl DescendantBlocks {
    /// Creates an empty `DescendantBlocks` list.
    #[inline]
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Creates an empty `DescendantBlocks` list with the specified capacity.
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }
}

impl Drop for DescendantBlocks {
    fn drop(&mut self) {
        let mut stack = std::mem::take(&mut self.0);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.descendant_blocks.0);
        }
    }
}

impl Clone for DescendantBlocks {
    fn clone(&self) -> Self {
        Self(self.0.iter().map(AccountBlock::copy).collect())
    }
}

impl PartialEq for DescendantBlocks {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for DescendantBlocks {}

impl PartialEq<Vec<AccountBlock>> for DescendantBlocks {
    fn eq(&self, other: &Vec<AccountBlock>) -> bool {
        self.0 == *other
    }
}

impl PartialEq<[AccountBlock]> for DescendantBlocks {
    fn eq(&self, other: &[AccountBlock]) -> bool {
        self.0.as_slice() == other
    }
}

impl Deref for DescendantBlocks {
    type Target = Vec<AccountBlock>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for DescendantBlocks {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl AsRef<[AccountBlock]> for DescendantBlocks {
    #[inline]
    fn as_ref(&self) -> &[AccountBlock] {
        &self.0
    }
}

impl From<Vec<AccountBlock>> for DescendantBlocks {
    #[inline]
    fn from(v: Vec<AccountBlock>) -> Self {
        Self(v)
    }
}

impl From<DescendantBlocks> for Vec<AccountBlock> {
    #[inline]
    fn from(mut v: DescendantBlocks) -> Self {
        std::mem::take(&mut v.0)
    }
}

impl FromIterator<AccountBlock> for DescendantBlocks {
    fn from_iter<I: IntoIterator<Item = AccountBlock>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl IntoIterator for DescendantBlocks {
    type Item = AccountBlock;
    type IntoIter = std::vec::IntoIter<AccountBlock>;

    fn into_iter(mut self) -> Self::IntoIter {
        std::mem::take(&mut self.0).into_iter()
    }
}

impl<'a> IntoIterator for &'a DescendantBlocks {
    type Item = &'a AccountBlock;
    type IntoIter = std::slice::Iter<'a, AccountBlock>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut DescendantBlocks {
    type Item = &'a mut AccountBlock;
    type IntoIter = std::slice::IterMut<'a, AccountBlock>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}

/// One entry of an account chain in the Network of Momentum block lattice (`nom.AccountBlock`).
#[derive(Default)]
pub struct AccountBlock {
    pub version: u64,
    pub chain_identifier: u64,
    pub block_type: u64,

    pub hash: Hash,
    pub previous_hash: Hash,
    pub height: u64,
    pub momentum_acknowledged: HashHeight,

    pub address: Address,

    // Send information
    pub to_address: Address,
    pub amount: BigInt,
    pub token_standard: ZenonTokenStandard,

    // Receive information
    pub from_block_hash: Hash,

    // Batch information
    pub descendant_blocks: DescendantBlocks,

    pub data: Vec<u8>,

    pub fused_plasma: u64,
    pub difficulty: u64,
    pub nonce: Nonce,
    pub base_plasma: u64,
    pub total_plasma: u64,

    pub changes_hash: Hash,

    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,
}

impl Clone for AccountBlock {
    /// Iterative deep copy matching Go's `AccountBlock.Copy()` (O(1) call stack).
    fn clone(&self) -> Self {
        self.copy()
    }
}

impl PartialEq for AccountBlock {
    /// Iterative structural equality (O(1) call stack).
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

impl Eq for AccountBlock {}

fn fmt_account_block_slice_debug(
    blocks: &[AccountBlock],
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    enum Step<'a> {
        Block(&'a AccountBlock),
        Comma,
        Tail(&'a AccountBlock),
    }

    let mut stack = Vec::with_capacity(blocks.len() * 2);
    for (i, block) in blocks.iter().enumerate().rev() {
        stack.push(Step::Block(block));
        if i > 0 {
            stack.push(Step::Comma);
        }
    }

    while let Some(step) = stack.pop() {
        match step {
            Step::Comma => f.write_str(", ")?,
            Step::Block(ab) => {
                write!(
                    f,
                    "AccountBlock {{ version: {:?}, chain_identifier: {:?}, block_type: {:?}, hash: {:?}, previous_hash: {:?}, height: {:?}, momentum_acknowledged: {:?}, address: {:?}, to_address: {:?}, amount: {:?}, token_standard: {:?}, from_block_hash: {:?}, descendant_blocks: DescendantBlocks([",
                    ab.version,
                    ab.chain_identifier,
                    ab.block_type,
                    ab.hash,
                    ab.previous_hash,
                    ab.height,
                    ab.momentum_acknowledged,
                    ab.address,
                    ab.to_address,
                    ab.amount,
                    ab.token_standard,
                    ab.from_block_hash,
                )?;
                stack.push(Step::Tail(ab));
                for (i, child) in ab.descendant_blocks.iter().enumerate().rev() {
                    stack.push(Step::Block(child));
                    if i > 0 {
                        stack.push(Step::Comma);
                    }
                }
            }
            Step::Tail(ab) => {
                write!(
                    f,
                    "]), data: {:?}, fused_plasma: {:?}, difficulty: {:?}, nonce: {:?}, base_plasma: {:?}, total_plasma: {:?}, changes_hash: {:?}, public_key: {:?}, signature: {:?} }}",
                    ab.data,
                    ab.fused_plasma,
                    ab.difficulty,
                    ab.nonce,
                    ab.base_plasma,
                    ab.total_plasma,
                    ab.changes_hash,
                    ab.public_key,
                    ab.signature,
                )?;
            }
        }
    }
    Ok(())
}

impl fmt::Debug for DescendantBlocks {
    /// Iterative `Debug` formatter (O(1) Rust call stack).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DescendantBlocks([")?;
        fmt_account_block_slice_debug(&self.0, f)?;
        f.write_str("])")
    }
}

impl fmt::Debug for AccountBlock {
    /// Iterative `Debug` formatter (O(1) Rust call stack).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_account_block_slice_debug(std::slice::from_ref(self), f)
    }
}

impl AccountBlock {
    /// Returns the block's `(Hash, Height)` identifier (`AccountBlock.Identifier`).
    #[inline]
    pub const fn identifier(&self) -> HashHeight {
        HashHeight {
            hash: self.hash,
            height: self.height,
        }
    }

    /// Returns the identifier of the block immediately preceding this block's transaction
    /// in the account chain (`AccountBlock.Previous`).
    ///
    /// Iteratively follows `descendant_blocks[0]` when descendants are present.
    pub fn previous(&self) -> HashHeight {
        let mut cur = self;
        while let Some(first) = cur.descendant_blocks.first() {
            cur = first;
        }
        HashHeight {
            hash: cur.previous_hash,
            height: cur.height.wrapping_sub(1),
        }
    }

    /// Returns this block's [`AccountHeader`] (`AccountBlock.Header`).
    #[inline]
    pub const fn header(&self) -> AccountHeader {
        AccountHeader {
            address: self.address,
            hash_height: HashHeight {
                hash: self.hash,
                height: self.height,
            },
        }
    }

    /// Returns an independent deep copy of this block and all descendants iteratively
    /// (`AccountBlock.Copy`).
    pub fn copy(&self) -> Self {
        fn shallow_copy(src: &AccountBlock) -> AccountBlock {
            AccountBlock {
                version: src.version,
                chain_identifier: src.chain_identifier,
                block_type: src.block_type,
                hash: src.hash,
                previous_hash: src.previous_hash,
                height: src.height,
                momentum_acknowledged: src.momentum_acknowledged,
                address: src.address,
                to_address: src.to_address,
                amount: src.amount.clone(),
                token_standard: src.token_standard,
                from_block_hash: src.from_block_hash,
                descendant_blocks: DescendantBlocks::with_capacity(src.descendant_blocks.len()),
                data: src.data.clone(),
                fused_plasma: src.fused_plasma,
                difficulty: src.difficulty,
                nonce: src.nonce.copy(),
                base_plasma: src.base_plasma,
                total_plasma: src.total_plasma,
                changes_hash: src.changes_hash,
                public_key: src.public_key.clone(),
                signature: src.signature.clone(),
            }
        }

        // Iterative DFS using parent frame stack.
        struct CloneFrame<'a> {
            src: &'a AccountBlock,
            dst: AccountBlock,
            next_child: usize,
        }

        let mut stack = vec![CloneFrame {
            src: self,
            dst: shallow_copy(self),
            next_child: 0,
        }];

        loop {
            let top = stack.last_mut().unwrap();
            if top.next_child < top.src.descendant_blocks.len() {
                let child_src = &top.src.descendant_blocks[top.next_child];
                top.next_child += 1;
                stack.push(CloneFrame {
                    src: child_src,
                    dst: shallow_copy(child_src),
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

    /// Returns the SHA3-256 hash of the concatenated hashes of `descendant_blocks` in order
    /// (`AccountBlock.DescendantBlocksHash`).
    ///
    /// With zero descendants, returns `SHA3_256(b"")`, NOT `Hash::ZERO`.
    pub fn descendant_blocks_hash(&self) -> Hash {
        let mut source = Vec::with_capacity(HASH_SIZE * self.descendant_blocks.len());
        for d in &self.descendant_blocks {
            source.extend_from_slice(d.hash.bytes());
        }
        Hash::new(&source)
    }

    /// Recomputes the canonical SHA3-256 block hash over all 16 covered fields in exact
    /// Go order (`AccountBlock.ComputeHash`).
    ///
    /// Excludes `base_plasma`, `total_plasma`, `changes_hash`, `public_key`, and `signature`.
    /// Neither reads nor mutates `self.hash`.
    pub fn compute_hash(&self) -> Hash {
        let amount_bytes = big_int_to_bytes(&self.amount);
        let desc_hash = self.descendant_blocks_hash();
        let data_hash = Hash::new(&self.data);
        let ma_bytes = self.momentum_acknowledged.bytes();

        let version_b = uint64_to_bytes(self.version);
        let chain_b = uint64_to_bytes(self.chain_identifier);
        let block_type_b = uint64_to_bytes(self.block_type);
        let height_b = uint64_to_bytes(self.height);
        let fused_b = uint64_to_bytes(self.fused_plasma);
        let diff_b = uint64_to_bytes(self.difficulty);

        let preimage = join_bytes(&[
            &version_b,
            &chain_b,
            &block_type_b,
            self.previous_hash.bytes(),
            &height_b,
            &ma_bytes,
            self.address.bytes(),
            self.to_address.bytes(),
            &amount_bytes,
            self.token_standard.bytes(),
            self.from_block_hash.bytes(),
            desc_hash.bytes(),
            data_hash.bytes(),
            &fused_b,
            &diff_b,
            &self.nonce.data,
        ]);
        Hash::new(&preimage)
    }

    /// Returns the address derived from `self.public_key` via `pub_key_to_address`
    /// (`AccountBlock.Producer`).
    pub fn producer(&self) -> Address {
        pub_key_to_address(&self.public_key)
    }

    /// Reports whether this block's `block_type` is a send type (`AccountBlock.IsSendBlock`).
    #[inline]
    pub const fn is_send_block(&self) -> bool {
        is_send_block(self.block_type)
    }

    /// Reports whether this block's `block_type` is a receive type (`AccountBlock.IsReceiveBlock`).
    #[inline]
    pub const fn is_receive_block(&self) -> bool {
        is_receive_block(self.block_type)
    }

    /// Verifies `self.signature` against `self.hash` using `self.public_key`, matching
    /// Go's `wallet.VerifySignature(ab.PublicKey, ab.Hash.Bytes(), ab.Signature)`.
    ///
    /// Returns `Err(NomError::BadPublicKeyLength(len))` when `public_key.len() != 32`,
    /// otherwise `Ok(bool)`.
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

    /// Converts this block and all descendants to [`AccountBlockProto`] iteratively
    /// (`AccountBlock.Proto`).
    pub fn to_proto(&self) -> AccountBlockProto {
        fn shallow_proto(ab: &AccountBlock) -> AccountBlockProto {
            AccountBlockProto {
                version: ab.version,
                chain_identifier: ab.chain_identifier,
                block_type: ab.block_type,
                hash: Some(ab.hash.to_proto()),
                previous_hash: Some(ab.previous_hash.to_proto()),
                height: ab.height,
                momentum_acknowledged: Some(ab.momentum_acknowledged.to_proto()),
                address: Some(ab.address.to_proto()),
                to_address: Some(ab.to_address.to_proto()),
                amount: big_int_to_bytes(&ab.amount),
                token_standard: ab.token_standard.bytes().to_vec(),
                from_block_hash: Some(ab.from_block_hash.to_proto()),
                descendant_blocks: Vec::with_capacity(ab.descendant_blocks.len()),
                data: ab.data.clone(),
                fused_plasma: ab.fused_plasma,
                difficulty: ab.difficulty,
                nonce: ab.nonce.serialize().to_vec(),
                base_plasma: ab.base_plasma,
                total_plasma: ab.total_plasma,
                changes_hash: Some(ab.changes_hash.to_proto()),
                public_key: ab.public_key.clone(),
                signature: ab.signature.clone(),
            }
        }

        struct ProtoFrame<'a> {
            src: &'a AccountBlock,
            dst: AccountBlockProto,
            next_child: usize,
        }

        let mut stack = vec![ProtoFrame {
            src: self,
            dst: shallow_proto(self),
            next_child: 0,
        }];

        loop {
            let top = stack.last_mut().unwrap();
            if top.next_child < top.src.descendant_blocks.len() {
                let child_src = &top.src.descendant_blocks[top.next_child];
                top.next_child += 1;
                stack.push(ProtoFrame {
                    src: child_src,
                    dst: shallow_proto(child_src),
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

    /// Decodes an `AccountBlock` from `Option<&AccountBlockProto>` (`nom.DeProtoAccountBlock`).
    pub fn from_proto(pb: Option<&AccountBlockProto>) -> Result<Self, NomError> {
        de_proto_account_block(pb)
    }

    /// Encodes the block as Protobuf wire bytes iteratively (`AccountBlock.Serialize`).
    ///
    /// Produces bytes identical to `proto.Marshal(ab.Proto())` while remaining O(1) stack
    /// depth even for deeply nested descendant trees.
    pub fn serialize(&self) -> Result<Vec<u8>, NomError> {
        encode_account_block_proto_iterative(self)
    }

    /// Decodes Protobuf wire bytes produced by [`AccountBlock::serialize`]
    /// (`nom.DeserializeAccountBlock`).
    pub fn deserialize(data: &[u8]) -> Result<Self, NomError> {
        deserialize_account_block(data)
    }

    /// Reports whether both blocks serialize to identical Protobuf bytes
    /// (`AccountBlock.EqualBytes`).
    pub fn equal_bytes(&self, other: &Self) -> bool {
        match (self.serialize(), other.serialize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }

    /// Converts this block and all descendants to [`AccountBlockMarshal`] iteratively
    /// (`AccountBlock.ToNomMarshalJson`).
    pub fn to_nom_marshal_json(&self) -> AccountBlockMarshal {
        fn shallow_marshal(ab: &AccountBlock) -> AccountBlockMarshal {
            AccountBlockMarshal {
                version: ab.version,
                chain_identifier: ab.chain_identifier,
                block_type: ab.block_type,
                hash: ab.hash,
                previous_hash: ab.previous_hash,
                height: ab.height,
                momentum_acknowledged: ab.momentum_acknowledged,
                address: ab.address,
                to_address: ab.to_address,
                amount: ab.amount.to_string(),
                token_standard: ab.token_standard,
                from_block_hash: ab.from_block_hash,
                descendant_blocks: DescendantBlockMarshals::with_capacity(
                    ab.descendant_blocks.len(),
                ),
                data: ab.data.clone(),
                fused_plasma: ab.fused_plasma,
                difficulty: ab.difficulty,
                nonce: ab.nonce.marshal_text(),
                base_plasma: ab.base_plasma,
                total_plasma: ab.total_plasma,
                changes_hash: ab.changes_hash,
                public_key: ab.public_key.clone(),
                signature: ab.signature.clone(),
            }
        }

        struct MarshalFrame<'a> {
            src: &'a AccountBlock,
            dst: AccountBlockMarshal,
            next_child: usize,
        }

        let mut stack = vec![MarshalFrame {
            src: self,
            dst: shallow_marshal(self),
            next_child: 0,
        }];

        loop {
            let top = stack.last_mut().unwrap();
            if top.next_child < top.src.descendant_blocks.len() {
                let child_src = &top.src.descendant_blocks[top.next_child];
                top.next_child += 1;
                stack.push(MarshalFrame {
                    src: child_src,
                    dst: shallow_marshal(child_src),
                    next_child: 0,
                });
            } else {
                let finished = stack.pop().unwrap().dst;
                if let Some(parent) = stack.last_mut() {
                    parent.dst.descendant_blocks.push(Some(finished));
                } else {
                    return finished;
                }
            }
        }
    }

    /// Encodes the block to compact JSON bytes iteratively (`AccountBlock.MarshalJSON`).
    pub fn marshal_json(&self) -> Result<Vec<u8>, NomError> {
        let wire = self.to_nom_marshal_json();
        serialize_account_block_marshal_json(&wire)
    }

    /// Decodes a JSON wire representation produced by [`AccountBlock::marshal_json`]
    /// iteratively (`AccountBlock.UnmarshalJSON`).
    ///
    /// Enforces [`MAX_AMOUNT_DIGITS`] (`77`), [`MAX_DESCENDANT_DEPTH`] (`10_000`),
    /// Go's `10_000`-delimiter nesting ceiling, null-descendant rejection by index,
    /// and valid 16-hex-char nonces at every level (including root).
    pub fn unmarshal_json(data: &[u8]) -> Result<Self, NomError> {
        let aux = parse_account_block_marshal_json(data)?;
        aux.check()?;
        let nonce = Nonce::from_hex(&aux.nonce)?;
        let mut block = aux.from_nom_marshal_json();
        block.nonce = nonce;
        Ok(block)
    }
}

/// Iterative Protobuf wire encoder for [`AccountBlock`] preserving exact tag order
/// (`1..=12`, repeated `13`, `14..=15`, `17..=23`) with O(1) Rust call stack.
fn encode_account_block_proto_iterative(root: &AccountBlock) -> Result<Vec<u8>, NomError> {
    // Tags 1..=12 serialized as an AccountBlockProto with fields 13..=23 defaulted,
    // and tags 14..=23 serialized as an AccountBlockProto with fields 1..=13 defaulted.
    // Because proto3 omits default scalar/empty-bytes/None-message fields, concatenating
    // `prefix || (0x6a || varint(len) || child)* || suffix` produces byte-for-byte identical
    // output to `prost::Message::encode_to_vec(&block.to_proto())`.
    fn encode_prefix(ab: &AccountBlock) -> Vec<u8> {
        let pb = AccountBlockProto {
            version: ab.version,
            chain_identifier: ab.chain_identifier,
            block_type: ab.block_type,
            hash: Some(ab.hash.to_proto()),
            previous_hash: Some(ab.previous_hash.to_proto()),
            height: ab.height,
            momentum_acknowledged: Some(ab.momentum_acknowledged.to_proto()),
            address: Some(ab.address.to_proto()),
            to_address: Some(ab.to_address.to_proto()),
            amount: big_int_to_bytes(&ab.amount),
            token_standard: ab.token_standard.bytes().to_vec(),
            from_block_hash: Some(ab.from_block_hash.to_proto()),
            descendant_blocks: Vec::new(),
            data: Vec::new(),
            fused_plasma: 0,
            difficulty: 0,
            nonce: Vec::new(),
            base_plasma: 0,
            total_plasma: 0,
            changes_hash: None,
            public_key: Vec::new(),
            signature: Vec::new(),
        };
        pb.encode_to_vec()
    }

    fn encode_suffix(ab: &AccountBlock) -> Vec<u8> {
        let pb = AccountBlockProto {
            version: 0,
            chain_identifier: 0,
            block_type: 0,
            hash: None,
            previous_hash: None,
            height: 0,
            momentum_acknowledged: None,
            address: None,
            to_address: None,
            amount: Vec::new(),
            token_standard: Vec::new(),
            from_block_hash: None,
            descendant_blocks: Vec::new(),
            data: ab.data.clone(),
            fused_plasma: ab.fused_plasma,
            difficulty: ab.difficulty,
            nonce: ab.nonce.serialize().to_vec(),
            base_plasma: ab.base_plasma,
            total_plasma: ab.total_plasma,
            changes_hash: Some(ab.changes_hash.to_proto()),
            public_key: ab.public_key.clone(),
            signature: ab.signature.clone(),
        };
        pb.encode_to_vec()
    }

    // Pass 1: BFS flatten so every child has index > parent.
    let mut nodes: Vec<&AccountBlock> = vec![root];
    let mut child_ranges: Vec<std::ops::Range<usize>> = Vec::new();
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

    let prefixes: Vec<Vec<u8>> = nodes.iter().map(|n| encode_prefix(n)).collect();
    let suffixes: Vec<Vec<u8>> = nodes.iter().map(|n| encode_suffix(n)).collect();

    // Tag 13, wire type 2 (length-delimited): (13 << 3) | 2 = 0x6a (1 byte).
    const DESCENDANT_TAG: u8 = (13 << 3) | 2;

    // Pass 2: bottom-up encoded size calculation.
    let mut total_lens = vec![0usize; nodes.len()];
    for idx in (0..nodes.len()).rev() {
        let mut len = prefixes[idx].len() + suffixes[idx].len();
        for c in child_ranges[idx].clone() {
            let child_len = total_lens[c];
            len += 1 + encoded_len_varint(child_len as u64) + child_len;
        }
        total_lens[idx] = len;
    }

    // Pass 3: top-down iterative emit.
    enum WriteStep {
        Node(usize),
        ChildHeader(usize),
        Suffix(usize),
    }

    let mut out = Vec::with_capacity(total_lens[0]);
    let mut stack = vec![WriteStep::Node(0)];
    while let Some(step) = stack.pop() {
        match step {
            WriteStep::Node(idx) => {
                out.extend_from_slice(&prefixes[idx]);
                stack.push(WriteStep::Suffix(idx));
                for c in child_ranges[idx].clone().rev() {
                    stack.push(WriteStep::Node(c));
                    stack.push(WriteStep::ChildHeader(c));
                }
            }
            WriteStep::ChildHeader(c) => {
                out.push(DESCENDANT_TAG);
                encode_varint(total_lens[c] as u64, &mut out);
            }
            WriteStep::Suffix(idx) => {
                out.extend_from_slice(&suffixes[idx]);
            }
        }
    }
    Ok(out)
}

/// Validates and converts an [`AccountBlockProto`] tree into an [`AccountBlock`] iteratively
/// (`nom.DeProtoAccountBlock`).
///
/// Preserves Go's exact validation order and error messages, wrapping descendant failures
/// with `"invalid descendant block at index {i}: ..."`. Never panics on malformed payloads.
pub fn de_proto_account_block(pb: Option<&AccountBlockProto>) -> Result<AccountBlock, NomError> {
    let Some(root_pb) = pb else {
        return Err(NomError::DeProtoNil("account block"));
    };

    fn decode_fields(pb: &AccountBlockProto) -> Result<AccountBlock, NomError> {
        let hash = de_proto_hash(pb.hash.as_ref()).map_err(|source| NomError::DeProtoField {
            field: "hash",
            source: Box::new(source),
        })?;
        let previous_hash =
            de_proto_hash(pb.previous_hash.as_ref()).map_err(|source| NomError::DeProtoField {
                field: "previous hash",
                source: Box::new(source),
            })?;
        let momentum_acknowledged = de_proto_hash_height(pb.momentum_acknowledged.as_ref())
            .map_err(|source| NomError::DeProtoField {
                field: "momentum acknowledged",
                source: Box::new(source),
            })?;
        let from_block_hash = de_proto_hash(pb.from_block_hash.as_ref()).map_err(|source| {
            NomError::DeProtoField {
                field: "from block hash",
                source: Box::new(source),
            }
        })?;
        let changes_hash =
            de_proto_hash(pb.changes_hash.as_ref()).map_err(|source| NomError::DeProtoField {
                field: "changes hash",
                source: Box::new(source),
            })?;
        let address =
            de_proto_address(pb.address.as_ref()).map_err(|source| NomError::DeProtoField {
                field: "address",
                source: Box::new(source),
            })?;
        let to_address =
            de_proto_address(pb.to_address.as_ref()).map_err(|source| NomError::DeProtoField {
                field: "to address",
                source: Box::new(source),
            })?;
        let token_standard =
            ZenonTokenStandard::from_bytes(&pb.token_standard).map_err(|source| {
                NomError::DeProtoField {
                    field: "token standard",
                    source: Box::new(source),
                }
            })?;
        let nonce =
            de_serialize_nonce(&pb.nonce).map_err(|e| NomError::DeProtoNonce(Box::new(e)))?;

        Ok(AccountBlock {
            version: pb.version,
            chain_identifier: pb.chain_identifier,
            block_type: pb.block_type,
            hash,
            previous_hash,
            height: pb.height,
            momentum_acknowledged,
            address,
            to_address,
            amount: bytes_to_big_int(&pb.amount),
            token_standard,
            from_block_hash,
            descendant_blocks: DescendantBlocks::with_capacity(pb.descendant_blocks.len()),
            data: pb.data.clone(),
            fused_plasma: pb.fused_plasma,
            difficulty: pb.difficulty,
            nonce,
            base_plasma: pb.base_plasma,
            total_plasma: pb.total_plasma,
            changes_hash,
            public_key: pb.public_key.clone(),
            signature: pb.signature.clone(),
        })
    }

    struct DeProtoFrame<'a> {
        pb: &'a AccountBlockProto,
        block: AccountBlock,
        next_child: usize,
        /// Child index within parent's `descendant_blocks` (`None` for root).
        index_in_parent: Option<usize>,
    }

    let root_block = decode_fields(root_pb)?;
    let mut stack = vec![DeProtoFrame {
        pb: root_pb,
        block: root_block,
        next_child: 0,
        index_in_parent: None,
    }];

    loop {
        let depth = stack.len() - 1;
        let top = stack.last_mut().unwrap();
        if top.next_child < top.pb.descendant_blocks.len() {
            let child_index = top.next_child;
            let child_pb = &top.pb.descendant_blocks[child_index];
            top.next_child += 1;

            if depth + 1 > MAX_DESCENDANT_DEPTH {
                let mut path: Vec<usize> = stack.iter().filter_map(|f| f.index_in_parent).collect();
                path.push(child_index);
                return Err(NomError::InvalidDescendantPath {
                    path,
                    source: Box::new(NomError::DescendantDepthExceeded {
                        max: MAX_DESCENDANT_DEPTH,
                    }),
                });
            }

            match decode_fields(child_pb) {
                Ok(child_block) => {
                    stack.push(DeProtoFrame {
                        pb: child_pb,
                        block: child_block,
                        next_child: 0,
                        index_in_parent: Some(child_index),
                    });
                }
                Err(leaf_err) => {
                    let mut path: Vec<usize> =
                        stack.iter().filter_map(|f| f.index_in_parent).collect();
                    path.push(child_index);
                    return Err(NomError::InvalidDescendantPath {
                        path,
                        source: Box::new(leaf_err),
                    });
                }
            }
        } else {
            let finished = stack.pop().unwrap().block;
            if let Some(parent) = stack.last_mut() {
                parent.block.descendant_blocks.push(finished);
            } else {
                return Ok(finished);
            }
        }
    }
}

/// Decodes Protobuf wire bytes into an [`AccountBlock`] iteratively
/// (`nom.DeserializeAccountBlock`).
///
/// Uses an iterative Protobuf wire decoder supporting up to [`MAX_DESCENDANT_DEPTH`]
/// (`10_000`) levels of nested descendants in O(1) Rust call stack, rejecting over-deep
/// wire payloads with [`NomError::ProtobufRecursionDepth`] before [`de_proto_account_block`]
/// runs.
pub fn deserialize_account_block(data: &[u8]) -> Result<AccountBlock, NomError> {
    let pb = AccountBlockProto::decode_iterative(data, MAX_DESCENDANT_DEPTH)?;
    de_proto_account_block(Some(&pb))
}

impl Commit for AccountBlock {
    fn identifier(&self) -> HashHeight {
        AccountBlock::identifier(self)
    }

    fn previous(&self) -> HashHeight {
        AccountBlock::previous(self)
    }

    fn serialize(&self) -> Result<Vec<u8>, DbError> {
        AccountBlock::serialize(self).map_err(|e| DbError::Other(e.to_string()))
    }
}

/// Pairs an [`AccountBlock`] with the [`Patch`] of account-store changes its insertion
/// produces (`nom.AccountBlockTransaction`).
#[derive(Clone, Debug)]
pub struct AccountBlockTransaction {
    pub block: AccountBlock,
    pub changes: Option<Patch>,
}

impl AccountBlockTransaction {
    /// Creates a new `AccountBlockTransaction`.
    pub fn new(block: AccountBlock, changes: Patch) -> Self {
        Self {
            block,
            changes: Some(changes),
        }
    }

    /// Returns the block's descendant blocks followed by the block itself, in chain order.
    pub fn get_commits(&self) -> Vec<Arc<dyn Commit>> {
        let mut list: Vec<Arc<dyn Commit>> =
            Vec::with_capacity(self.block.descendant_blocks.len() + 1);
        for descendant in &self.block.descendant_blocks {
            list.push(Arc::new(descendant.clone()));
        }
        list.push(Arc::new(self.block.clone()));
        list
    }

    /// Transfers ownership of the patch, clearing the internal reference (`StealChanges`).
    pub fn steal_changes(&mut self) -> Patch {
        self.changes.take().unwrap_or_default()
    }
}

impl Transaction for AccountBlockTransaction {
    fn get_commits(&self) -> Vec<Arc<dyn Commit>> {
        AccountBlockTransaction::get_commits(self)
    }

    fn steal_changes(&mut self) -> Patch {
        AccountBlockTransaction::steal_changes(self)
    }
}

/// Stack-safe container for [`AccountBlockMarshal`]'s nullable descendant list
/// (`Vec<Option<AccountBlockMarshal>>`).
///
/// Implements iterative [`Drop`] so dropping trees nested up to [`MAX_DESCENDANT_DEPTH`]
/// (`10_000`) uses O(1) call stack while allowing `AccountBlockMarshal { ..Default::default() }`.
#[derive(Default)]
pub struct DescendantBlockMarshals(pub Vec<Option<AccountBlockMarshal>>);

impl DescendantBlockMarshals {
    /// Creates an empty `DescendantBlockMarshals` list.
    #[inline]
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Creates an empty `DescendantBlockMarshals` list with the specified capacity.
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }
}

impl Drop for DescendantBlockMarshals {
    fn drop(&mut self) {
        let mut stack: Vec<AccountBlockMarshal> =
            std::mem::take(&mut self.0).into_iter().flatten().collect();
        while let Some(mut node) = stack.pop() {
            for child in std::mem::take(&mut node.descendant_blocks.0)
                .into_iter()
                .flatten()
            {
                stack.push(child);
            }
        }
    }
}

impl Clone for DescendantBlockMarshals {
    fn clone(&self) -> Self {
        Self(self.0.iter().map(|opt| opt.as_ref().cloned()).collect())
    }
}

impl PartialEq for DescendantBlockMarshals {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for DescendantBlockMarshals {}

impl Deref for DescendantBlockMarshals {
    type Target = Vec<Option<AccountBlockMarshal>>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for DescendantBlockMarshals {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl From<Vec<Option<AccountBlockMarshal>>> for DescendantBlockMarshals {
    #[inline]
    fn from(v: Vec<Option<AccountBlockMarshal>>) -> Self {
        Self(v)
    }
}

impl Serialize for DescendantBlockMarshals {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        BoundedMarshalSliceRef {
            list: &self.0,
            depth: 1,
        }
        .serialize(serializer)
    }
}

/// JSON wire representation of [`AccountBlock`] (`nom.AccountBlockMarshal`).
///
/// Renders `amount` as a base-10 string and `nonce` as a 16-char hex string, uses
/// `"usedPlasma"` for `total_plasma`, and stores `descendant_blocks` as
/// [`DescendantBlockMarshals`] so JSON `null` entries are preserved and rejected by
/// index in [`AccountBlockMarshal::check`].
#[derive(Default)]
pub struct AccountBlockMarshal {
    pub version: u64,
    pub chain_identifier: u64,
    pub block_type: u64,

    pub hash: Hash,
    pub previous_hash: Hash,
    pub height: u64,
    pub momentum_acknowledged: HashHeight,

    pub address: Address,

    pub to_address: Address,
    pub amount: String,
    pub token_standard: ZenonTokenStandard,

    pub from_block_hash: Hash,

    pub descendant_blocks: DescendantBlockMarshals,

    pub data: Vec<u8>,

    pub fused_plasma: u64,
    pub difficulty: u64,
    pub nonce: String,
    pub base_plasma: u64,
    pub total_plasma: u64,

    pub changes_hash: Hash,

    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,
}

impl Clone for AccountBlockMarshal {
    fn clone(&self) -> Self {
        fn shallow(src: &AccountBlockMarshal) -> AccountBlockMarshal {
            AccountBlockMarshal {
                version: src.version,
                chain_identifier: src.chain_identifier,
                block_type: src.block_type,
                hash: src.hash,
                previous_hash: src.previous_hash,
                height: src.height,
                momentum_acknowledged: src.momentum_acknowledged,
                address: src.address,
                to_address: src.to_address,
                amount: src.amount.clone(),
                token_standard: src.token_standard,
                from_block_hash: src.from_block_hash,
                descendant_blocks: DescendantBlockMarshals::with_capacity(
                    src.descendant_blocks.len(),
                ),
                data: src.data.clone(),
                fused_plasma: src.fused_plasma,
                difficulty: src.difficulty,
                nonce: src.nonce.clone(),
                base_plasma: src.base_plasma,
                total_plasma: src.total_plasma,
                changes_hash: src.changes_hash,
                public_key: src.public_key.clone(),
                signature: src.signature.clone(),
            }
        }

        struct Frame<'a> {
            src: &'a AccountBlockMarshal,
            dst: AccountBlockMarshal,
            next_child: usize,
        }

        let mut stack = vec![Frame {
            src: self,
            dst: shallow(self),
            next_child: 0,
        }];

        loop {
            let top = stack.last_mut().unwrap();
            if top.next_child < top.src.descendant_blocks.len() {
                let idx = top.next_child;
                top.next_child += 1;
                match &top.src.descendant_blocks[idx] {
                    None => top.dst.descendant_blocks.push(None),
                    Some(child) => stack.push(Frame {
                        src: child,
                        dst: shallow(child),
                        next_child: 0,
                    }),
                }
            } else {
                let finished = stack.pop().unwrap().dst;
                if let Some(parent) = stack.last_mut() {
                    parent.dst.descendant_blocks.push(Some(finished));
                } else {
                    return finished;
                }
            }
        }
    }
}

impl PartialEq for AccountBlockMarshal {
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
                match (ca, cb) {
                    (None, None) => {}
                    (Some(x), Some(y)) => stack.push((x, y)),
                    _ => return false,
                }
            }
        }
        true
    }
}

impl Eq for AccountBlockMarshal {}

fn fmt_account_block_marshal_slice_debug(
    blocks: &[Option<AccountBlockMarshal>],
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    enum Step<'a> {
        Block(&'a AccountBlockMarshal),
        SomePrefix,
        SomeSuffix,
        NoneLiteral,
        Comma,
        Tail(&'a AccountBlockMarshal),
    }

    let mut stack = Vec::with_capacity(blocks.len() * 3);
    for (i, opt) in blocks.iter().enumerate().rev() {
        match opt {
            None => stack.push(Step::NoneLiteral),
            Some(block) => {
                stack.push(Step::SomeSuffix);
                stack.push(Step::Block(block));
                stack.push(Step::SomePrefix);
            }
        }
        if i > 0 {
            stack.push(Step::Comma);
        }
    }

    while let Some(step) = stack.pop() {
        match step {
            Step::Comma => f.write_str(", ")?,
            Step::NoneLiteral => f.write_str("None")?,
            Step::SomePrefix => f.write_str("Some(")?,
            Step::SomeSuffix => f.write_str(")")?,
            Step::Block(ab) => {
                write!(
                    f,
                    "AccountBlockMarshal {{ version: {:?}, chain_identifier: {:?}, block_type: {:?}, hash: {:?}, previous_hash: {:?}, height: {:?}, momentum_acknowledged: {:?}, address: {:?}, to_address: {:?}, amount: {:?}, token_standard: {:?}, from_block_hash: {:?}, descendant_blocks: DescendantBlockMarshals([",
                    ab.version,
                    ab.chain_identifier,
                    ab.block_type,
                    ab.hash,
                    ab.previous_hash,
                    ab.height,
                    ab.momentum_acknowledged,
                    ab.address,
                    ab.to_address,
                    ab.amount,
                    ab.token_standard,
                    ab.from_block_hash,
                )?;
                stack.push(Step::Tail(ab));
                for (i, child_opt) in ab.descendant_blocks.iter().enumerate().rev() {
                    match child_opt {
                        None => stack.push(Step::NoneLiteral),
                        Some(child) => {
                            stack.push(Step::SomeSuffix);
                            stack.push(Step::Block(child));
                            stack.push(Step::SomePrefix);
                        }
                    }
                    if i > 0 {
                        stack.push(Step::Comma);
                    }
                }
            }
            Step::Tail(ab) => {
                write!(
                    f,
                    "]), data: {:?}, fused_plasma: {:?}, difficulty: {:?}, nonce: {:?}, base_plasma: {:?}, total_plasma: {:?}, changes_hash: {:?}, public_key: {:?}, signature: {:?} }}",
                    ab.data,
                    ab.fused_plasma,
                    ab.difficulty,
                    ab.nonce,
                    ab.base_plasma,
                    ab.total_plasma,
                    ab.changes_hash,
                    ab.public_key,
                    ab.signature,
                )?;
            }
        }
    }
    Ok(())
}

impl fmt::Debug for DescendantBlockMarshals {
    /// Iterative `Debug` formatter (O(1) Rust call stack).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DescendantBlockMarshals([")?;
        fmt_account_block_marshal_slice_debug(&self.0, f)?;
        f.write_str("])")
    }
}

impl fmt::Debug for AccountBlockMarshal {
    /// Iterative `Debug` formatter (O(1) Rust call stack).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        enum Step<'a> {
            Block(&'a AccountBlockMarshal),
            SomePrefix,
            SomeSuffix,
            NoneLiteral,
            Comma,
            Tail(&'a AccountBlockMarshal),
        }

        let mut stack = vec![Step::Block(self)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Comma => f.write_str(", ")?,
                Step::NoneLiteral => f.write_str("None")?,
                Step::SomePrefix => f.write_str("Some(")?,
                Step::SomeSuffix => f.write_str(")")?,
                Step::Block(ab) => {
                    write!(
                        f,
                        "AccountBlockMarshal {{ version: {:?}, chain_identifier: {:?}, block_type: {:?}, hash: {:?}, previous_hash: {:?}, height: {:?}, momentum_acknowledged: {:?}, address: {:?}, to_address: {:?}, amount: {:?}, token_standard: {:?}, from_block_hash: {:?}, descendant_blocks: DescendantBlockMarshals([",
                        ab.version,
                        ab.chain_identifier,
                        ab.block_type,
                        ab.hash,
                        ab.previous_hash,
                        ab.height,
                        ab.momentum_acknowledged,
                        ab.address,
                        ab.to_address,
                        ab.amount,
                        ab.token_standard,
                        ab.from_block_hash,
                    )?;
                    stack.push(Step::Tail(ab));
                    for (i, child_opt) in ab.descendant_blocks.iter().enumerate().rev() {
                        match child_opt {
                            None => stack.push(Step::NoneLiteral),
                            Some(child) => {
                                stack.push(Step::SomeSuffix);
                                stack.push(Step::Block(child));
                                stack.push(Step::SomePrefix);
                            }
                        }
                        if i > 0 {
                            stack.push(Step::Comma);
                        }
                    }
                }
                Step::Tail(ab) => {
                    write!(
                        f,
                        "]), data: {:?}, fused_plasma: {:?}, difficulty: {:?}, nonce: {:?}, base_plasma: {:?}, total_plasma: {:?}, changes_hash: {:?}, public_key: {:?}, signature: {:?} }}",
                        ab.data,
                        ab.fused_plasma,
                        ab.difficulty,
                        ab.nonce,
                        ab.base_plasma,
                        ab.total_plasma,
                        ab.changes_hash,
                        ab.public_key,
                        ab.signature,
                    )?;
                }
            }
        }
        Ok(())
    }
}

impl AccountBlockMarshal {
    /// Iteratively validates the wire form before any `BigInt` amount is parsed
    /// (`AccountBlockMarshal.Check`):
    ///
    /// - rejects `amount.len() > MAX_AMOUNT_DIGITS` (`77`) at every level;
    /// - rejects invalid/missing `nonce` on every descendant (`depth > 0`);
    /// - rejects descendants nested deeper than [`MAX_DESCENDANT_DEPTH`] (`10_000`);
    /// - rejects `None` (`null`) descendant entries by index.
    ///
    /// Failures below the root are wrapped once into a [`DescendantError`] carrying the
    /// root-to-leaf index path. Runs in O(N) time and O(1) Rust call stack.
    pub fn check(&self) -> Result<(), NomError> {
        struct CheckFrame<'a> {
            node: &'a AccountBlockMarshal,
            next_child: usize,
            /// Index of this frame inside its parent's `descendant_blocks` (`None` for root).
            index_in_parent: Option<usize>,
        }

        let check_node = |node: &AccountBlockMarshal, depth: usize| -> Result<(), NomError> {
            if node.amount.len() > MAX_AMOUNT_DIGITS {
                return Err(NomError::AmountTooLong {
                    len: node.amount.len(),
                    max: MAX_AMOUNT_DIGITS,
                });
            }
            if depth > 0 {
                Nonce::from_hex(&node.nonce)?;
            }
            if !node.descendant_blocks.is_empty() && depth + 1 > MAX_DESCENDANT_DEPTH {
                return Err(NomError::DescendantDepthExceeded {
                    max: MAX_DESCENDANT_DEPTH,
                });
            }
            Ok(())
        };

        check_node(self, 0)?;

        let mut stack = vec![CheckFrame {
            node: self,
            next_child: 0,
            index_in_parent: None,
        }];

        while !stack.is_empty() {
            let depth = stack.len() - 1;
            let top = stack.last_mut().unwrap();
            if top.next_child < top.node.descendant_blocks.len() {
                let child_index = top.next_child;
                let child_opt = &top.node.descendant_blocks[child_index];
                top.next_child += 1;

                match child_opt {
                    None => {
                        let leaf_err = NomError::NullDescendant { index: child_index };
                        if depth == 0 {
                            return Err(leaf_err);
                        }
                        let path: Vec<usize> =
                            stack.iter().filter_map(|f| f.index_in_parent).collect();
                        return Err(NomError::Descendant(DescendantError::new(path, leaf_err)));
                    }
                    Some(child) => {
                        if let Err(leaf_err) = check_node(child, depth + 1) {
                            let mut path: Vec<usize> =
                                stack.iter().filter_map(|f| f.index_in_parent).collect();
                            path.push(child_index);
                            return Err(NomError::Descendant(DescendantError::new(path, leaf_err)));
                        }
                        stack.push(CheckFrame {
                            node: child,
                            next_child: 0,
                            index_in_parent: Some(child_index),
                        });
                    }
                }
            } else {
                stack.pop();
            }
        }

        Ok(())
    }

    /// Converts this wire form into an [`AccountBlock`] iteratively
    /// (`AccountBlockMarshal.FromNomMarshalJson`).
    ///
    /// Does not validate: unparseable `amount` silently decodes to `0` (`string_to_big_int`),
    /// invalid `nonce` silently remains `Nonce::ZERO`, and any `None` descendant entry is
    /// skipped. All JSON decoders call [`AccountBlockMarshal::check`] first.
    pub fn from_nom_marshal_json(&self) -> AccountBlock {
        fn shallow_from(ab: &AccountBlockMarshal) -> AccountBlock {
            let mut nonce = Nonce::ZERO;
            let _ = nonce.unmarshal_text(&ab.nonce);
            AccountBlock {
                version: ab.version,
                chain_identifier: ab.chain_identifier,
                block_type: ab.block_type,
                hash: ab.hash,
                previous_hash: ab.previous_hash,
                height: ab.height,
                momentum_acknowledged: ab.momentum_acknowledged,
                address: ab.address,
                to_address: ab.to_address,
                amount: string_to_big_int(&ab.amount),
                token_standard: ab.token_standard,
                from_block_hash: ab.from_block_hash,
                descendant_blocks: DescendantBlocks::with_capacity(ab.descendant_blocks.len()),
                data: ab.data.clone(),
                fused_plasma: ab.fused_plasma,
                difficulty: ab.difficulty,
                nonce,
                base_plasma: ab.base_plasma,
                total_plasma: ab.total_plasma,
                changes_hash: ab.changes_hash,
                public_key: ab.public_key.clone(),
                signature: ab.signature.clone(),
            }
        }

        struct ConvertFrame<'a> {
            src: &'a AccountBlockMarshal,
            dst: AccountBlock,
            next_child: usize,
        }

        let mut stack = vec![ConvertFrame {
            src: self,
            dst: shallow_from(self),
            next_child: 0,
        }];

        loop {
            let top = stack.last_mut().unwrap();
            if top.next_child < top.src.descendant_blocks.len() {
                let idx = top.next_child;
                top.next_child += 1;
                if let Some(child_src) = &top.src.descendant_blocks[idx] {
                    stack.push(ConvertFrame {
                        src: child_src,
                        dst: shallow_from(child_src),
                        next_child: 0,
                    });
                }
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

    /// Encodes this wire form to compact JSON bytes iteratively.
    pub fn marshal_json(&self) -> Result<Vec<u8>, NomError> {
        serialize_account_block_marshal_json(self)
    }

    /// Decodes a JSON byte slice into an `AccountBlockMarshal` iteratively.
    pub fn unmarshal_json(data: &[u8]) -> Result<Self, NomError> {
        parse_account_block_marshal_json(data)
    }
}

/// Helper wrapper to serialize `Vec<u8>` via a custom serializer function inside `SerializeStruct`.
struct DataBytes<'a>(&'a [u8]);
impl Serialize for DataBytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_bytes_as_b64_string(self.0, serializer)
    }
}

struct NullableBytes<'a>(&'a [u8]);
impl Serialize for NullableBytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_bytes_as_nullable_b64(self.0, serializer)
    }
}

struct BoundedMarshalRef<'a> {
    block: &'a AccountBlockMarshal,
    depth: usize,
}

struct BoundedOptMarshalRef<'a> {
    opt: &'a Option<AccountBlockMarshal>,
    depth: usize,
}

struct BoundedMarshalSliceRef<'a> {
    list: &'a [Option<AccountBlockMarshal>],
    depth: usize,
}

impl Serialize for BoundedMarshalRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.depth > MAX_SERDE_RECURSION_DEPTH {
            return Err(serde::ser::Error::custom(format!(
                "descendant block recursion depth exceeds serde limit ({MAX_SERDE_RECURSION_DEPTH}); use AccountBlockMarshal::marshal_json for deeper trees"
            )));
        }
        let ab = self.block;
        let mut s = serializer.serialize_struct("AccountBlockMarshal", 22)?;
        s.serialize_field("version", &ab.version)?;
        s.serialize_field("chainIdentifier", &ab.chain_identifier)?;
        s.serialize_field("blockType", &ab.block_type)?;
        s.serialize_field("hash", &ab.hash)?;
        s.serialize_field("previousHash", &ab.previous_hash)?;
        s.serialize_field("height", &ab.height)?;
        s.serialize_field("momentumAcknowledged", &ab.momentum_acknowledged)?;
        s.serialize_field("address", &ab.address)?;
        s.serialize_field("toAddress", &ab.to_address)?;
        s.serialize_field("amount", &ab.amount)?;
        s.serialize_field("tokenStandard", &ab.token_standard)?;
        s.serialize_field("fromBlockHash", &ab.from_block_hash)?;
        s.serialize_field(
            "descendantBlocks",
            &BoundedMarshalSliceRef {
                list: &ab.descendant_blocks,
                depth: self.depth + 1,
            },
        )?;
        s.serialize_field("data", &DataBytes(&ab.data))?;
        s.serialize_field("fusedPlasma", &ab.fused_plasma)?;
        s.serialize_field("difficulty", &ab.difficulty)?;
        s.serialize_field("nonce", &ab.nonce)?;
        s.serialize_field("basePlasma", &ab.base_plasma)?;
        s.serialize_field("usedPlasma", &ab.total_plasma)?;
        s.serialize_field("changesHash", &ab.changes_hash)?;
        s.serialize_field("publicKey", &NullableBytes(&ab.public_key))?;
        s.serialize_field("signature", &NullableBytes(&ab.signature))?;
        s.end()
    }
}

impl Serialize for BoundedOptMarshalRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.opt {
            None => serializer.serialize_none(),
            Some(block) => BoundedMarshalRef {
                block,
                depth: self.depth,
            }
            .serialize(serializer),
        }
    }
}

impl Serialize for BoundedMarshalSliceRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if !self.list.is_empty() && self.depth > MAX_SERDE_RECURSION_DEPTH {
            return Err(serde::ser::Error::custom(format!(
                "descendant block recursion depth exceeds serde limit ({MAX_SERDE_RECURSION_DEPTH}); use AccountBlockMarshal::marshal_json for deeper trees"
            )));
        }
        let mut seq = serializer.serialize_seq(Some(self.list.len()))?;
        for opt in self.list {
            seq.serialize_element(&BoundedOptMarshalRef {
                opt,
                depth: self.depth,
            })?;
        }
        seq.end()
    }
}

impl Serialize for AccountBlockMarshal {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        BoundedMarshalRef {
            block: self,
            depth: 0,
        }
        .serialize(serializer)
    }
}

/// `DeserializeSeed` merging a JSON object into an existing [`HashHeight`] in place
/// (matching Go `encoding/json`'s repeated-key merge semantics for value structs).
struct MergeHashHeight<'a>(&'a mut HashHeight);

impl<'de> DeserializeSeed<'de> for MergeHashHeight<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct HashHeightVisitor<'a>(&'a mut HashHeight);

        impl<'de> Visitor<'de> for HashHeightVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a HashHeight JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                Ok(())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
                Ok(())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                while let Some(key) = map.next_key::<String>()? {
                    if go_json_key_eq(&key, "hash") {
                        if let Some(h) = map.next_value::<Option<Hash>>()? {
                            self.0.hash = h;
                        }
                    } else if go_json_key_eq(&key, "height") {
                        if let Some(h) = map.next_value::<Option<u64>>()? {
                            self.0.height = h;
                        }
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(())
            }
        }

        deserializer.deserialize_any(HashHeightVisitor(self.0))
    }
}

/// `DeserializeSeed` that merges a JSON object into an existing [`AccountBlockMarshal`]
/// (matching Go `encoding/json`'s repeated-key merge behavior), enforcing
/// [`MAX_SERDE_RECURSION_DEPTH`] so non-depth-limited deserializers (such as
/// `serde_json::from_value`) return a clean error instead of overflowing the stack.
struct MergeAccountBlockMarshal<'a> {
    block: &'a mut AccountBlockMarshal,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for MergeAccountBlockMarshal<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if self.depth > MAX_SERDE_RECURSION_DEPTH {
            return Err(serde::de::Error::custom(format!(
                "descendant block recursion depth exceeds serde limit ({MAX_SERDE_RECURSION_DEPTH}); use AccountBlock::unmarshal_json for deeper trees"
            )));
        }

        struct MergeVisitor<'a> {
            block: &'a mut AccountBlockMarshal,
            depth: usize,
        }

        impl<'de> Visitor<'de> for MergeVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an AccountBlock JSON object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                Ok(())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
                Ok(())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
                let block = self.block;
                let depth = self.depth;
                while let Some(key) = map.next_key::<String>()? {
                    if go_json_key_eq(&key, "version") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            block.version = v;
                        }
                    } else if go_json_key_eq(&key, "chainIdentifier") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            block.chain_identifier = v;
                        }
                    } else if go_json_key_eq(&key, "blockType") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            block.block_type = v;
                        }
                    } else if go_json_key_eq(&key, "hash") {
                        if let Some(v) = map.next_value::<Option<Hash>>()? {
                            block.hash = v;
                        }
                    } else if go_json_key_eq(&key, "previousHash") {
                        if let Some(v) = map.next_value::<Option<Hash>>()? {
                            block.previous_hash = v;
                        }
                    } else if go_json_key_eq(&key, "height") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            block.height = v;
                        }
                    } else if go_json_key_eq(&key, "momentumAcknowledged") {
                        map.next_value_seed(MergeHashHeight(&mut block.momentum_acknowledged))?;
                    } else if go_json_key_eq(&key, "address") {
                        if let Some(v) = map.next_value::<Option<Address>>()? {
                            block.address = v;
                        }
                    } else if go_json_key_eq(&key, "toAddress") {
                        if let Some(v) = map.next_value::<Option<Address>>()? {
                            block.to_address = v;
                        }
                    } else if go_json_key_eq(&key, "amount") {
                        if let Some(v) = map.next_value::<Option<String>>()? {
                            block.amount = v;
                        }
                    } else if go_json_key_eq(&key, "tokenStandard") {
                        if let Some(v) = map.next_value::<Option<ZenonTokenStandard>>()? {
                            block.token_standard = v;
                        }
                    } else if go_json_key_eq(&key, "fromBlockHash") {
                        if let Some(v) = map.next_value::<Option<Hash>>()? {
                            block.from_block_hash = v;
                        }
                    } else if go_json_key_eq(&key, "descendantBlocks") {
                        map.next_value_seed(MergeDescendantList {
                            list: &mut block.descendant_blocks,
                            depth: depth + 1,
                        })?;
                    } else if go_json_key_eq(&key, "data") {
                        map.next_value_seed(MergeGoJsonBytes(&mut block.data))?;
                    } else if go_json_key_eq(&key, "fusedPlasma") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            block.fused_plasma = v;
                        }
                    } else if go_json_key_eq(&key, "difficulty") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            block.difficulty = v;
                        }
                    } else if go_json_key_eq(&key, "nonce") {
                        if let Some(v) = map.next_value::<Option<String>>()? {
                            block.nonce = v;
                        }
                    } else if go_json_key_eq(&key, "basePlasma") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            block.base_plasma = v;
                        }
                    } else if go_json_key_eq(&key, "usedPlasma") {
                        if let Some(v) = map.next_value::<Option<u64>>()? {
                            block.total_plasma = v;
                        }
                    } else if go_json_key_eq(&key, "changesHash") {
                        if let Some(v) = map.next_value::<Option<Hash>>()? {
                            block.changes_hash = v;
                        }
                    } else if go_json_key_eq(&key, "publicKey") {
                        map.next_value_seed(MergeGoJsonBytes(&mut block.public_key))?;
                    } else if go_json_key_eq(&key, "signature") {
                        map.next_value_seed(MergeGoJsonBytes(&mut block.signature))?;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(())
            }
        }

        deserializer.deserialize_any(MergeVisitor {
            block: self.block,
            depth: self.depth,
        })
    }
}

struct MergeDescendantElem<'a> {
    slot: &'a mut Option<AccountBlockMarshal>,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for MergeDescendantElem<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct ElemVisitor<'a> {
            slot: &'a mut Option<AccountBlockMarshal>,
            depth: usize,
        }

        impl<'de> Visitor<'de> for ElemVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a descendant AccountBlock object or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                *self.slot = None;
                Ok(())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
                *self.slot = None;
                Ok(())
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> {
                if self.depth > MAX_SERDE_RECURSION_DEPTH {
                    return Err(serde::de::Error::custom(format!(
                        "descendant block recursion depth exceeds serde limit ({MAX_SERDE_RECURSION_DEPTH}); use AccountBlock::unmarshal_json for deeper trees"
                    )));
                }
                let slot = self.slot.get_or_insert_with(AccountBlockMarshal::default);
                let seed = MergeAccountBlockMarshal {
                    block: slot,
                    depth: self.depth,
                };
                seed.deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }

        deserializer.deserialize_any(ElemVisitor {
            slot: self.slot,
            depth: self.depth,
        })
    }
}

struct MergeDescendantList<'a> {
    list: &'a mut Vec<Option<AccountBlockMarshal>>,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for MergeDescendantList<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct ListVisitor<'a> {
            list: &'a mut Vec<Option<AccountBlockMarshal>>,
            depth: usize,
        }

        impl<'de> Visitor<'de> for ListVisitor<'_> {
            type Value = ();

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array of descendant AccountBlocks or null")
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
                self.list.clear();
                Ok(())
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<(), E> {
                self.list.clear();
                Ok(())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                let mut i = 0usize;
                loop {
                    let mut slot = if i < self.list.len() {
                        self.list[i].take()
                    } else {
                        None
                    };
                    if seq
                        .next_element_seed(MergeDescendantElem {
                            slot: &mut slot,
                            depth: self.depth,
                        })?
                        .is_some()
                    {
                        if i < self.list.len() {
                            self.list[i] = slot;
                        } else {
                            self.list.push(slot);
                        }
                        i += 1;
                    } else {
                        break;
                    }
                }
                self.list.truncate(i);
                Ok(())
            }
        }

        deserializer.deserialize_any(ListVisitor {
            list: self.list,
            depth: self.depth,
        })
    }
}

/// Note: when driven by `serde_json`, invalid raw UTF-8 bytes and lone UTF-16 surrogates
/// are rejected by `serde_json`, and descendant nesting is capped at [`MAX_SERDE_RECURSION_DEPTH`].
/// Use [`AccountBlockMarshal::unmarshal_json`] for full Go `encoding/json` byte-for-byte parity.
impl<'de> Deserialize<'de> for AccountBlockMarshal {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut block = AccountBlockMarshal::default();
        MergeAccountBlockMarshal {
            block: &mut block,
            depth: 0,
        }
        .deserialize(deserializer)?;
        Ok(block)
    }
}

struct BoundedAccountBlockRef<'a> {
    block: &'a AccountBlock,
    depth: usize,
}

struct BoundedAccountBlockSliceRef<'a> {
    list: &'a [AccountBlock],
    depth: usize,
}

impl Serialize for BoundedAccountBlockRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.depth > MAX_SERDE_RECURSION_DEPTH {
            return Err(serde::ser::Error::custom(format!(
                "descendant block recursion depth exceeds serde limit ({MAX_SERDE_RECURSION_DEPTH}); use AccountBlock::marshal_json for deeper trees"
            )));
        }
        let ab = self.block;
        let amount_str = ab.amount.to_string();
        let mut s = serializer.serialize_struct("AccountBlock", 22)?;
        s.serialize_field("version", &ab.version)?;
        s.serialize_field("chainIdentifier", &ab.chain_identifier)?;
        s.serialize_field("blockType", &ab.block_type)?;
        s.serialize_field("hash", &ab.hash)?;
        s.serialize_field("previousHash", &ab.previous_hash)?;
        s.serialize_field("height", &ab.height)?;
        s.serialize_field("momentumAcknowledged", &ab.momentum_acknowledged)?;
        s.serialize_field("address", &ab.address)?;
        s.serialize_field("toAddress", &ab.to_address)?;
        s.serialize_field("amount", &amount_str)?;
        s.serialize_field("tokenStandard", &ab.token_standard)?;
        s.serialize_field("fromBlockHash", &ab.from_block_hash)?;
        s.serialize_field(
            "descendantBlocks",
            &BoundedAccountBlockSliceRef {
                list: &ab.descendant_blocks,
                depth: self.depth + 1,
            },
        )?;
        s.serialize_field("data", &DataBytes(&ab.data))?;
        s.serialize_field("fusedPlasma", &ab.fused_plasma)?;
        s.serialize_field("difficulty", &ab.difficulty)?;
        s.serialize_field("nonce", &ab.nonce)?;
        s.serialize_field("basePlasma", &ab.base_plasma)?;
        s.serialize_field("usedPlasma", &ab.total_plasma)?;
        s.serialize_field("changesHash", &ab.changes_hash)?;
        s.serialize_field("publicKey", &NullableBytes(&ab.public_key))?;
        s.serialize_field("signature", &NullableBytes(&ab.signature))?;
        s.end()
    }
}

impl Serialize for BoundedAccountBlockSliceRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if !self.list.is_empty() && self.depth > MAX_SERDE_RECURSION_DEPTH {
            return Err(serde::ser::Error::custom(format!(
                "descendant block recursion depth exceeds serde limit ({MAX_SERDE_RECURSION_DEPTH}); use AccountBlock::marshal_json for deeper trees"
            )));
        }
        let mut seq = serializer.serialize_seq(Some(self.list.len()))?;
        for child in self.list {
            seq.serialize_element(&BoundedAccountBlockRef {
                block: child,
                depth: self.depth,
            })?;
        }
        seq.end()
    }
}

impl Serialize for AccountBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        BoundedAccountBlockRef {
            block: self,
            depth: 0,
        }
        .serialize(serializer)
    }
}

/// Note: when driven by `serde_json`, invalid raw UTF-8 bytes and lone UTF-16 surrogates
/// are rejected by `serde_json`, and descendant nesting is capped at [`MAX_SERDE_RECURSION_DEPTH`].
/// Use [`AccountBlock::unmarshal_json`] for full Go `encoding/json` byte-for-byte parity.
impl<'de> Deserialize<'de> for AccountBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let aux = AccountBlockMarshal::deserialize(deserializer)?;
        aux.check().map_err(serde::de::Error::custom)?;
        let nonce = Nonce::from_hex(&aux.nonce).map_err(serde::de::Error::custom)?;
        let mut block = aux.from_nom_marshal_json();
        block.nonce = nonce;
        Ok(block)
    }
}
