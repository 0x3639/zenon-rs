//! `AccountBlock`, `Nonce`, `AccountBlockTransaction`, and `AccountBlockMarshal`.
//!
//! 1:1 port of Go `chain/nom/account_block.go` with iterative (stack-safe) tree operations
//! supporting up to [`MAX_DESCENDANT_DEPTH`] (`10_000`) levels without thread-stack overflow.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::str::FromStr;

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeSeq, SerializeStruct};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_common::bytes::{bytes_to_wire_int, string_to_wire_int, wire_int_to_bytes};
use zenon_common::crypto::{ed25519_pubkey_to_address, verify_ed25519};
use zenon_common::encoding::hex::{decode_hex_exact, encode_hex_stack};
use zenon_common::math::WireInt;
use zenon_common::types::{
    de_proto_address, de_proto_hash, de_proto_hash_height, AccountHeader, Address, Hash,
    HashHeight, ZenonTokenStandard,
};
use zenon_store::Patch;

use crate::content::EMPTY_SHA3;
use crate::error::{DescendantError, NomError};
use crate::json::{
    decode_b64_opt, match_ascii_field, merge_opt, next_text, parse_account_block_marshal_json,
    serialize_account_block_json, serialize_account_block_marshal_json, B64Bytes, GoMapTarget,
    GoMergeMap, NullableB64Bytes, AB_JSON_FIELDS,
};
use crate::proto::{
    account_block_proto_encoded_len, encode_account_block_proto_direct, AccountBlockProto,
};

pub const BLOCK_TYPE_GENESIS_RECEIVE: u64 = 1;
pub const BLOCK_TYPE_USER_SEND: u64 = 2;
pub const BLOCK_TYPE_USER_RECEIVE: u64 = 3;
pub const BLOCK_TYPE_CONTRACT_SEND: u64 = 4;
pub const BLOCK_TYPE_CONTRACT_RECEIVE: u64 = 5;

pub const NONCE_SIZE: usize = 8;
pub const MAX_DESCENDANT_DEPTH: usize = 10_000;
pub const MAX_AMOUNT_DIGITS: usize = 77;
pub const MAX_SERDE_RECURSION_DEPTH: usize = 64;

#[inline]
pub const fn is_send_block(block_type: u64) -> bool {
    block_type == BLOCK_TYPE_USER_SEND || block_type == BLOCK_TYPE_CONTRACT_SEND
}

#[inline]
pub const fn is_receive_block(block_type: u64) -> bool {
    block_type == BLOCK_TYPE_USER_RECEIVE
        || block_type == BLOCK_TYPE_CONTRACT_RECEIVE
        || block_type == BLOCK_TYPE_GENESIS_RECEIVE
}

macro_rules! eq_ab_fields {
    ($a:expr, $b:expr) => {
        $a.version == $b.version
            && $a.chain_identifier == $b.chain_identifier
            && $a.block_type == $b.block_type
            && $a.hash == $b.hash
            && $a.previous_hash == $b.previous_hash
            && $a.height == $b.height
            && $a.momentum_acknowledged == $b.momentum_acknowledged
            && $a.address == $b.address
            && $a.to_address == $b.to_address
            && $a.amount == $b.amount
            && $a.token_standard == $b.token_standard
            && $a.from_block_hash == $b.from_block_hash
            && $a.data == $b.data
            && $a.fused_plasma == $b.fused_plasma
            && $a.difficulty == $b.difficulty
            && $a.nonce == $b.nonce
            && $a.base_plasma == $b.base_plasma
            && $a.total_plasma == $b.total_plasma
            && $a.changes_hash == $b.changes_hash
            && $a.public_key == $b.public_key
            && $a.signature == $b.signature
    };
}

macro_rules! fmt_ab_head {
    ($f:expr, $prefix:literal, $ab:expr) => {
        write!(
            $f,
            concat!(
                $prefix,
                " {{ version: {:?}, chain_identifier: {:?}, block_type: {:?}, hash: {:?}, previous_hash: {:?}, height: {:?}, momentum_acknowledged: {:?}, address: {:?}, to_address: {:?}, amount: {:?}, token_standard: {:?}, from_block_hash: {:?}, descendant_blocks: "
            ),
            $ab.version,
            $ab.chain_identifier,
            $ab.block_type,
            $ab.hash,
            $ab.previous_hash,
            $ab.height,
            $ab.momentum_acknowledged,
            $ab.address,
            $ab.to_address,
            $ab.amount,
            $ab.token_standard,
            $ab.from_block_hash,
        )
    };
}

macro_rules! fmt_ab_tail {
    ($f:expr, $close:literal, $ab:expr) => {
        write!(
            $f,
            concat!(
                $close,
                ", data: {:?}, fused_plasma: {:?}, difficulty: {:?}, nonce: {:?}, base_plasma: {:?}, total_plasma: {:?}, changes_hash: {:?}, public_key: {:?}, signature: {:?} }}"
            ),
            $ab.data,
            $ab.fused_plasma,
            $ab.difficulty,
            $ab.nonce,
            $ab.base_plasma,
            $ab.total_plasma,
            $ab.changes_hash,
            $ab.public_key,
            $ab.signature,
        )
    };
}

macro_rules! build_ab_like {
    ($ty:ident, $s:expr, amount: $amt:expr, nonce: $nonce:expr, descendants: $desc:expr) => {
        $ty {
            version: $s.version,
            chain_identifier: $s.chain_identifier,
            block_type: $s.block_type,
            hash: $s.hash,
            previous_hash: $s.previous_hash,
            height: $s.height,
            momentum_acknowledged: $s.momentum_acknowledged,
            address: $s.address,
            to_address: $s.to_address,
            amount: $amt,
            token_standard: $s.token_standard,
            from_block_hash: $s.from_block_hash,
            descendant_blocks: $desc,
            data: $s.data.clone(),
            fused_plasma: $s.fused_plasma,
            difficulty: $s.difficulty,
            nonce: $nonce,
            base_plasma: $s.base_plasma,
            total_plasma: $s.total_plasma,
            changes_hash: $s.changes_hash,
            public_key: $s.public_key.clone(),
            signature: $s.signature.clone(),
        }
    };
}

pub(crate) use {eq_ab_fields, fmt_ab_head, fmt_ab_tail};

// ---------------------------------------------------------------------------
// Generic iterative (O(1) stack) tree helpers shared by AccountBlock / Proto / Marshal
// ---------------------------------------------------------------------------

pub(crate) fn map_tree_iter<S, D>(
    root: &S,
    shallow: impl Fn(&S) -> D,
    children: impl Fn(&S) -> &[S],
    push_child: impl Fn(&mut D, D),
) -> D {
    struct Frame<'a, S, D> {
        src: &'a S,
        dst: D,
        next: usize,
    }

    let mut stack = vec![Frame {
        src: root,
        dst: shallow(root),
        next: 0,
    }];
    loop {
        let top = stack.last_mut().expect("stack non-empty");
        let kids = children(top.src);
        if top.next < kids.len() {
            let child = &kids[top.next];
            top.next += 1;
            stack.push(Frame {
                src: child,
                dst: shallow(child),
                next: 0,
            });
        } else {
            let done = stack.pop().expect("stack non-empty").dst;
            if let Some(parent) = stack.last_mut() {
                push_child(&mut parent.dst, done);
            } else {
                return done;
            }
        }
    }
}

pub(crate) fn eq_tree_iter<T>(
    a: &T,
    b: &T,
    same_fields: impl Fn(&T, &T) -> bool,
    children: impl Fn(&T) -> &[T],
) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((x, y)) = stack.pop() {
        let (kx, ky) = (children(x), children(y));
        if kx.len() != ky.len() || !same_fields(x, y) {
            return false;
        }
        for pair in kx.iter().zip(ky) {
            stack.push(pair);
        }
    }
    true
}

pub(crate) fn fmt_tree_debug<T>(
    roots: &[T],
    write_head: impl Fn(&T, &mut fmt::Formatter<'_>) -> fmt::Result,
    children: impl Fn(&T) -> &[T],
    write_tail: impl Fn(&T, &mut fmt::Formatter<'_>) -> fmt::Result,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    enum Step<'a, T> {
        Node(&'a T),
        Comma,
        Tail(&'a T),
    }

    let mut stack = Vec::with_capacity(roots.len() * 2);
    for (i, node) in roots.iter().enumerate().rev() {
        stack.push(Step::Node(node));
        if i > 0 {
            stack.push(Step::Comma);
        }
    }
    while let Some(step) = stack.pop() {
        match step {
            Step::Comma => f.write_str(", ")?,
            Step::Node(node) => {
                write_head(node, f)?;
                stack.push(Step::Tail(node));
                for (i, child) in children(node).iter().enumerate().rev() {
                    stack.push(Step::Node(child));
                    if i > 0 {
                        stack.push(Step::Comma);
                    }
                }
            }
            Step::Tail(node) => write_tail(node, f)?,
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Nonce
// ---------------------------------------------------------------------------

/// 8-byte proof-of-work nonce of an [`AccountBlock`].
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nonce {
    pub data: [u8; NONCE_SIZE],
}

impl Nonce {
    pub const ZERO: Self = Self {
        data: [0u8; NONCE_SIZE],
    };

    pub const fn new(data: [u8; NONCE_SIZE]) -> Self {
        Self { data }
    }

    #[inline]
    pub const fn copy(&self) -> Self {
        *self
    }

    pub fn marshal_text(&self) -> String {
        let buf = encode_hex_stack::<NONCE_SIZE, 16>(&self.data);
        String::from_utf8(buf.to_vec()).expect("hex is ASCII")
    }

    pub fn unmarshal_text(&mut self, input: &str) -> Result<(), NomError> {
        self.data = decode_hex_exact(input).map_err(|_| NomError::InvalidNonceHex)?;
        Ok(())
    }

    pub fn from_hex(input: &str) -> Result<Self, NomError> {
        let mut n = Self::ZERO;
        n.unmarshal_text(input)?;
        Ok(n)
    }

    #[inline]
    pub fn serialize(&self) -> &[u8] {
        &self.data
    }

    pub fn deserialize(bytes: &[u8]) -> Result<Self, NomError> {
        de_serialize_nonce(bytes)
    }
}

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
        let buf = encode_hex_stack::<NONCE_SIZE, 16>(&self.data);
        f.write_str(std::str::from_utf8(&buf).expect("hex is ASCII"))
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
        let buf = encode_hex_stack::<NONCE_SIZE, 16>(&self.data);
        serializer.serialize_str(std::str::from_utf8(&buf).expect("hex is ASCII"))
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

// ---------------------------------------------------------------------------
// Stack-safe descendant containers (`DescendantBlocks`, `DescendantBlockMarshals`)
// ---------------------------------------------------------------------------

macro_rules! impl_vec_wrapper {
    ($wrapper:ident, $elem:ty) => {
        impl $wrapper {
            #[inline]
            pub fn new() -> Self {
                Self(Vec::new())
            }
            #[inline]
            pub fn with_capacity(capacity: usize) -> Self {
                Self(Vec::with_capacity(capacity))
            }
        }
        impl PartialEq for $wrapper {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }
        impl Eq for $wrapper {}
        impl Deref for $wrapper {
            type Target = Vec<$elem>;
            #[inline]
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }
        impl DerefMut for $wrapper {
            #[inline]
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.0
            }
        }
        impl From<Vec<$elem>> for $wrapper {
            #[inline]
            fn from(v: Vec<$elem>) -> Self {
                Self(v)
            }
        }
    };
}

/// Stack-safe container for [`AccountBlock`]'s descendant blocks (`Vec<AccountBlock>`).
#[derive(Default)]
pub struct DescendantBlocks(pub Vec<AccountBlock>);

impl_vec_wrapper!(DescendantBlocks, AccountBlock);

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
impl AsRef<[AccountBlock]> for DescendantBlocks {
    #[inline]
    fn as_ref(&self) -> &[AccountBlock] {
        &self.0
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

// ---------------------------------------------------------------------------
// AccountBlock
// ---------------------------------------------------------------------------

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
    pub to_address: Address,
    pub amount: WireInt,
    pub token_standard: ZenonTokenStandard,
    pub from_block_hash: Hash,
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
    fn clone(&self) -> Self {
        self.copy()
    }
}

impl PartialEq for AccountBlock {
    fn eq(&self, other: &Self) -> bool {
        eq_tree_iter(
            self,
            other,
            |a, b| eq_ab_fields!(a, b),
            |n| &n.descendant_blocks,
        )
    }
}
impl Eq for AccountBlock {}

fn fmt_ab_slice(blocks: &[AccountBlock], f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt_tree_debug(
        blocks,
        |ab, f| {
            fmt_ab_head!(f, "AccountBlock", ab)?;
            f.write_str("DescendantBlocks([")
        },
        |ab| &ab.descendant_blocks,
        |ab, f| fmt_ab_tail!(f, "])", ab),
        f,
    )
}

impl fmt::Debug for DescendantBlocks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DescendantBlocks([")?;
        fmt_ab_slice(&self.0, f)?;
        f.write_str("])")
    }
}

impl fmt::Debug for AccountBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_ab_slice(std::slice::from_ref(self), f)
    }
}

impl AccountBlock {
    #[inline]
    pub const fn identifier(&self) -> HashHeight {
        HashHeight {
            hash: self.hash,
            height: self.height,
        }
    }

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

    pub fn copy(&self) -> Self {
        map_tree_iter(
            self,
            |s| {
                build_ab_like!(
                    AccountBlock,
                    s,
                    amount: s.amount.clone(),
                    nonce: s.nonce.copy(),
                    descendants: DescendantBlocks::with_capacity(s.descendant_blocks.len())
                )
            },
            |s| &s.descendant_blocks,
            |p, c| p.descendant_blocks.push(c),
        )
    }

    pub fn descendant_blocks_hash(&self) -> Hash {
        const INLINE_CAP: usize = 16;
        let n = self.descendant_blocks.len();
        if n == 0 {
            return EMPTY_SHA3;
        }
        if n <= INLINE_CAP {
            let mut parts: [&[u8]; INLINE_CAP] = [&[]; INLINE_CAP];
            for (slot, d) in parts.iter_mut().zip(self.descendant_blocks.iter()) {
                *slot = d.hash.bytes();
            }
            return Hash::from_parts(&parts[..n]);
        }
        let parts: Vec<&[u8]> = self
            .descendant_blocks
            .iter()
            .map(|d| d.hash.bytes())
            .collect();
        Hash::from_parts(&parts)
    }

    /// Recomputes the canonical SHA3-256 block hash over all 16 covered fields in exact Go order.
    /// Zero heap allocations: `[u8; 306]` stack buffer for `WireInt::Inline`, stack prefix/suffix
    /// streaming via `Hash::from_parts` for `WireInt::Oversized`.
    pub fn compute_hash(&self) -> Hash {
        let desc_hash = self.descendant_blocks_hash();
        let data_hash = if self.data.is_empty() {
            EMPTY_SHA3
        } else {
            Hash::new(&self.data)
        };
        let ma = self.momentum_acknowledged.bytes();

        let mut buf = [0u8; 306];
        buf[0..8].copy_from_slice(&self.version.to_be_bytes());
        buf[8..16].copy_from_slice(&self.chain_identifier.to_be_bytes());
        buf[16..24].copy_from_slice(&self.block_type.to_be_bytes());
        buf[24..56].copy_from_slice(self.previous_hash.as_bytes());
        buf[56..64].copy_from_slice(&self.height.to_be_bytes());
        buf[64..104].copy_from_slice(&ma);
        buf[104..124].copy_from_slice(self.address.as_bytes());
        buf[124..144].copy_from_slice(self.to_address.as_bytes());
        buf[176..186].copy_from_slice(self.token_standard.as_bytes());
        buf[186..218].copy_from_slice(self.from_block_hash.as_bytes());
        buf[218..250].copy_from_slice(desc_hash.as_bytes());
        buf[250..282].copy_from_slice(data_hash.as_bytes());
        buf[282..290].copy_from_slice(&self.fused_plasma.to_be_bytes());
        buf[290..298].copy_from_slice(&self.difficulty.to_be_bytes());
        buf[298..306].copy_from_slice(&self.nonce.data);

        match &self.amount {
            WireInt::Inline { mag, .. } => {
                buf[144..176].copy_from_slice(&mag.to_be_bytes_32());
                Hash::new(&buf)
            }
            WireInt::Oversized { mag_be, .. } => {
                Hash::from_parts(&[&buf[..144], mag_be, &buf[176..306]])
            }
        }
    }

    pub fn producer(&self) -> Address {
        ed25519_pubkey_to_address(&self.public_key)
    }

    #[inline]
    pub const fn is_send_block(&self) -> bool {
        is_send_block(self.block_type)
    }

    #[inline]
    pub const fn is_receive_block(&self) -> bool {
        is_receive_block(self.block_type)
    }

    pub fn is_valid_signature(&self) -> bool {
        verify_ed25519(&self.public_key, self.hash.bytes(), &self.signature)
    }

    pub fn to_proto(&self) -> AccountBlockProto {
        map_tree_iter(
            self,
            |ab| AccountBlockProto {
                version: ab.version,
                chain_identifier: ab.chain_identifier,
                block_type: ab.block_type,
                hash: Some(ab.hash.to_proto()),
                previous_hash: Some(ab.previous_hash.to_proto()),
                height: ab.height,
                momentum_acknowledged: Some(ab.momentum_acknowledged.to_proto()),
                address: Some(ab.address.to_proto()),
                to_address: Some(ab.to_address.to_proto()),
                amount: wire_int_to_bytes(&ab.amount),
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
            },
            |ab| &ab.descendant_blocks,
            |p, c| p.descendant_blocks.push(c),
        )
    }

    pub fn from_proto(pb: Option<&AccountBlockProto>) -> Result<Self, NomError> {
        de_proto_account_block(pb)
    }

    #[must_use]
    pub fn proto_encoded_len(&self) -> usize {
        account_block_proto_encoded_len(self, true)
    }

    /// Encoded length without the base and total plasma of this block and its descendants
    /// (go-zenon-v1 `ProtoSizeMinExecuted`). Execution sets those two fields, so this is the least
    /// a served block can take up once it is executed.
    #[must_use]
    pub fn proto_encoded_len_without_plasma(&self) -> usize {
        account_block_proto_encoded_len(self, false)
    }

    pub fn serialize(&self) -> Result<Vec<u8>, NomError> {
        let mut stack = vec![self];
        while let Some(block) = stack.pop() {
            block.check_amount()?;
            stack.extend(block.descendant_blocks.iter());
        }
        Ok(encode_account_block_proto_direct(self))
    }

    /// go-zenon-v1 keeps an amount in 256 unsigned bits: any other value has no wire form.
    pub(crate) fn check_amount(&self) -> Result<(), NomError> {
        if self.amount.is_negative() {
            return Err(NomError::NegativeAmount);
        }
        if matches!(self.amount, WireInt::Oversized { .. }) {
            return Err(NomError::AmountBytesTooLong);
        }
        Ok(())
    }

    pub fn deserialize(data: &[u8]) -> Result<Self, NomError> {
        deserialize_account_block(data)
    }

    pub fn equal_bytes(&self, other: &Self) -> bool {
        encode_account_block_proto_direct(self) == encode_account_block_proto_direct(other)
    }

    pub fn to_nom_marshal_json(&self) -> AccountBlockMarshal {
        map_tree_iter(
            self,
            |ab| {
                build_ab_like!(
                    AccountBlockMarshal,
                    ab,
                    amount: ab.amount.to_dec_string(),
                    nonce: ab.nonce.marshal_text(),
                    descendants: DescendantBlockMarshals::with_capacity(ab.descendant_blocks.len())
                )
            },
            |ab| &ab.descendant_blocks,
            |p, c| p.descendant_blocks.push(Some(c)),
        )
    }

    pub fn marshal_json(&self) -> Result<Vec<u8>, NomError> {
        serialize_account_block_json(self)
    }

    pub fn unmarshal_json(data: &[u8]) -> Result<Self, NomError> {
        parse_account_block_marshal_json(data)?.into_validated_block()
    }
}

pub fn de_proto_account_block(pb: Option<&AccountBlockProto>) -> Result<AccountBlock, NomError> {
    let Some(root_pb) = pb else {
        return Err(NomError::DeProtoNil("account block"));
    };

    fn decode_fields(pb: &AccountBlockProto) -> Result<AccountBlock, NomError> {
        let f_err = |field: &'static str| {
            move |source| NomError::DeProtoField {
                field,
                source: Box::new(source),
            }
        };
        Ok(AccountBlock {
            version: pb.version,
            chain_identifier: pb.chain_identifier,
            block_type: pb.block_type,
            hash: de_proto_hash(pb.hash.as_ref()).map_err(f_err("hash"))?,
            previous_hash: de_proto_hash(pb.previous_hash.as_ref())
                .map_err(f_err("previous hash"))?,
            height: pb.height,
            momentum_acknowledged: de_proto_hash_height(pb.momentum_acknowledged.as_ref())
                .map_err(f_err("momentum acknowledged"))?,
            from_block_hash: de_proto_hash(pb.from_block_hash.as_ref())
                .map_err(f_err("from block hash"))?,
            changes_hash: de_proto_hash(pb.changes_hash.as_ref()).map_err(f_err("changes hash"))?,
            address: de_proto_address(pb.address.as_ref()).map_err(f_err("address"))?,
            to_address: de_proto_address(pb.to_address.as_ref()).map_err(f_err("to address"))?,
            token_standard: ZenonTokenStandard::from_bytes(&pb.token_standard)
                .map_err(f_err("token standard"))?,
            nonce: de_serialize_nonce(&pb.nonce)
                .map_err(|e| NomError::DeProtoNonce(Box::new(e)))?,
            amount: if pb.amount.len() <= 32 {
                bytes_to_wire_int(&pb.amount)
            } else {
                return Err(NomError::AmountBytesTooLong);
            },
            descendant_blocks: DescendantBlocks::with_capacity(pb.descendant_blocks.len()),
            data: pb.data.clone(),
            fused_plasma: pb.fused_plasma,
            difficulty: pb.difficulty,
            base_plasma: pb.base_plasma,
            total_plasma: pb.total_plasma,
            public_key: pb.public_key.clone(),
            signature: pb.signature.clone(),
        })
    }

    struct Frame<'a> {
        pb: &'a AccountBlockProto,
        block: AccountBlock,
        next: usize,
        idx_in_parent: Option<usize>,
    }

    let mut stack = vec![Frame {
        pb: root_pb,
        block: decode_fields(root_pb)?,
        next: 0,
        idx_in_parent: None,
    }];

    loop {
        let depth = stack.len() - 1;
        let top = stack.last_mut().expect("stack non-empty");
        if top.next < top.pb.descendant_blocks.len() {
            let child_idx = top.next;
            let child_pb = &top.pb.descendant_blocks[child_idx];
            top.next += 1;

            let err_path = |s: &[Frame<'_>]| -> Vec<usize> {
                let mut p: Vec<usize> = s.iter().filter_map(|f| f.idx_in_parent).collect();
                p.push(child_idx);
                p
            };

            if depth + 1 > MAX_DESCENDANT_DEPTH {
                return Err(NomError::InvalidDescendantPath {
                    path: err_path(&stack),
                    source: Box::new(NomError::DescendantDepthExceeded {
                        max: MAX_DESCENDANT_DEPTH,
                    }),
                });
            }
            match decode_fields(child_pb) {
                Ok(block) => stack.push(Frame {
                    pb: child_pb,
                    block,
                    next: 0,
                    idx_in_parent: Some(child_idx),
                }),
                Err(source) => {
                    return Err(NomError::InvalidDescendantPath {
                        path: err_path(&stack),
                        source: Box::new(source),
                    });
                }
            }
        } else {
            let done = stack.pop().expect("stack non-empty").block;
            if let Some(parent) = stack.last_mut() {
                parent.block.descendant_blocks.push(done);
            } else {
                return Ok(done);
            }
        }
    }
}

pub fn deserialize_account_block(data: &[u8]) -> Result<AccountBlock, NomError> {
    let pb = AccountBlockProto::decode_iterative(data, MAX_DESCENDANT_DEPTH)?;
    de_proto_account_block(Some(&pb))
}

/// Pairs an [`AccountBlock`] with the [`Patch`] of account-store changes its insertion produces.
#[derive(Clone, Debug)]
pub struct AccountBlockTransaction {
    pub block: AccountBlock,
    pub changes: Option<Patch>,
}

impl AccountBlockTransaction {
    pub fn new(block: AccountBlock, changes: Patch) -> Self {
        Self {
            block,
            changes: Some(changes),
        }
    }

    /// Returns the account blocks in commit order: direct `descendant_blocks` first, followed by
    /// the parent `block` (matching Go `AccountBlockTransaction.GetCommits()`).
    pub fn blocks(&self) -> Vec<&AccountBlock> {
        let mut list = Vec::with_capacity(self.block.descendant_blocks.len() + 1);
        for d in &self.block.descendant_blocks {
            list.push(d);
        }
        list.push(&self.block);
        list
    }

    pub fn steal_changes(&mut self) -> Patch {
        self.changes.take().unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// DescendantBlockMarshals & AccountBlockMarshal (Go wire JSON form)
// ---------------------------------------------------------------------------

/// Stack-safe container for [`AccountBlockMarshal`]'s nullable descendant list (#213).
#[derive(Default)]
pub struct DescendantBlockMarshals(pub Vec<Option<AccountBlockMarshal>>);

impl_vec_wrapper!(DescendantBlockMarshals, Option<AccountBlockMarshal>);

impl Drop for DescendantBlockMarshals {
    fn drop(&mut self) {
        let mut stack: Vec<AccountBlockMarshal> =
            std::mem::take(&mut self.0).into_iter().flatten().collect();
        while let Some(mut node) = stack.pop() {
            stack.extend(
                std::mem::take(&mut node.descendant_blocks.0)
                    .into_iter()
                    .flatten(),
            );
        }
    }
}

impl Clone for DescendantBlockMarshals {
    fn clone(&self) -> Self {
        Self(self.0.iter().map(|opt| opt.as_ref().cloned()).collect())
    }
}

impl Serialize for DescendantBlockMarshals {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        BoundedOptMarshalSlice {
            list: &self.0,
            depth: 1,
        }
        .serialize(serializer)
    }
}

/// JSON wire representation of [`AccountBlock`] (`nom.AccountBlockMarshal`).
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

fn map_marshal_tree<D>(
    root: &AccountBlockMarshal,
    shallow: impl Fn(&AccountBlockMarshal) -> D,
    push_child: impl Fn(&mut D, Option<D>),
) -> D {
    struct Frame<'a, D> {
        src: &'a AccountBlockMarshal,
        dst: D,
        next: usize,
    }
    let mut stack = vec![Frame {
        src: root,
        dst: shallow(root),
        next: 0,
    }];
    loop {
        let top = stack.last_mut().expect("stack non-empty");
        if top.next < top.src.descendant_blocks.len() {
            let idx = top.next;
            top.next += 1;
            match &top.src.descendant_blocks[idx] {
                None => push_child(&mut top.dst, None),
                Some(child) => stack.push(Frame {
                    src: child,
                    dst: shallow(child),
                    next: 0,
                }),
            }
        } else {
            let done = stack.pop().expect("stack non-empty").dst;
            if let Some(parent) = stack.last_mut() {
                push_child(&mut parent.dst, Some(done));
            } else {
                return done;
            }
        }
    }
}

impl Clone for AccountBlockMarshal {
    fn clone(&self) -> Self {
        map_marshal_tree(
            self,
            |s| {
                build_ab_like!(
                    AccountBlockMarshal,
                    s,
                    amount: s.amount.clone(),
                    nonce: s.nonce.clone(),
                    descendants: DescendantBlockMarshals::with_capacity(s.descendant_blocks.len())
                )
            },
            |p, c| p.descendant_blocks.push(c),
        )
    }
}

impl PartialEq for AccountBlockMarshal {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((a, b)) = stack.pop() {
            if !eq_ab_fields!(a, b) || a.descendant_blocks.len() != b.descendant_blocks.len() {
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

enum MarshalDebugStep<'a> {
    Block(&'a AccountBlockMarshal),
    SomePrefix,
    SomeSuffix,
    NoneLit,
    Comma,
    Tail(&'a AccountBlockMarshal),
}

fn push_opt_marshal_debug<'a>(
    items: &'a [Option<AccountBlockMarshal>],
    stack: &mut Vec<MarshalDebugStep<'a>>,
) {
    for (i, opt) in items.iter().enumerate().rev() {
        match opt {
            None => stack.push(MarshalDebugStep::NoneLit),
            Some(block) => {
                stack.push(MarshalDebugStep::SomeSuffix);
                stack.push(MarshalDebugStep::Block(block));
                stack.push(MarshalDebugStep::SomePrefix);
            }
        }
        if i > 0 {
            stack.push(MarshalDebugStep::Comma);
        }
    }
}

fn run_marshal_debug(
    mut stack: Vec<MarshalDebugStep<'_>>,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    while let Some(step) = stack.pop() {
        match step {
            MarshalDebugStep::Comma => f.write_str(", ")?,
            MarshalDebugStep::NoneLit => f.write_str("None")?,
            MarshalDebugStep::SomePrefix => f.write_str("Some(")?,
            MarshalDebugStep::SomeSuffix => f.write_str(")")?,
            MarshalDebugStep::Block(ab) => {
                fmt_ab_head!(f, "AccountBlockMarshal", ab)?;
                f.write_str("DescendantBlockMarshals([")?;
                stack.push(MarshalDebugStep::Tail(ab));
                push_opt_marshal_debug(&ab.descendant_blocks, &mut stack);
            }
            MarshalDebugStep::Tail(ab) => fmt_ab_tail!(f, "])", ab)?,
        }
    }
    Ok(())
}

impl fmt::Debug for DescendantBlockMarshals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DescendantBlockMarshals([")?;
        let mut stack = Vec::with_capacity(self.0.len() * 3);
        push_opt_marshal_debug(&self.0, &mut stack);
        run_marshal_debug(stack, f)?;
        f.write_str("])")
    }
}

impl fmt::Debug for AccountBlockMarshal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        run_marshal_debug(vec![MarshalDebugStep::Block(self)], f)
    }
}

/// Accepts what go-zenon-v1 `common.ParseDecimal(s, 77)` accepts: ASCII digits with an optional
/// sign, where a `+` counts toward the 77 characters, a `-` does not and only allows zero.
fn check_amount(s: &str) -> Result<(), NomError> {
    let (digits, negative) = match s.strip_prefix('-') {
        Some(digits) => (digits, true),
        None => (s, false),
    };
    if digits.len() > MAX_AMOUNT_DIGITS {
        return Err(NomError::AmountTooLong {
            len: digits.len(),
            max: MAX_AMOUNT_DIGITS,
        });
    }
    let digits = match digits.strip_prefix('+') {
        Some(rest) if !negative => rest,
        _ => digits,
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NomError::InvalidAmount);
    }
    if negative && digits.bytes().any(|b| b != b'0') {
        return Err(NomError::NegativeAmount);
    }
    Ok(())
}

impl AccountBlockMarshal {
    /// What an empty JSON object decodes to: a missing amount is zero, an empty one is invalid.
    pub(crate) fn empty() -> Self {
        Self {
            amount: "0".to_owned(),
            ..Self::default()
        }
    }

    /// Takes an `amount` value from JSON; null is zero. Any other one is checked at once, so that
    /// a repeated key cannot hide a bad one.
    pub(crate) fn set_amount(&mut self, text: Option<String>) -> Result<(), NomError> {
        self.amount = match text {
            Some(text) => {
                check_amount(&text)?;
                text
            }
            None => "0".to_owned(),
        };
        Ok(())
    }

    /// Takes a `nonce` value from JSON. Null leaves the block without one, which is the empty
    /// string here.
    pub(crate) fn set_nonce(&mut self, text: Option<String>) -> Result<(), NomError> {
        self.nonce = match text {
            Some(text) => {
                Nonce::from_hex(&text)?;
                text
            }
            None => String::new(),
        };
        Ok(())
    }

    /// Every block, the descendants included, must have a nonce by the end of its JSON object.
    pub(crate) fn require_nonce(&self) -> Result<Nonce, NomError> {
        Nonce::from_hex(&self.nonce)
    }

    /// Iteratively validates the wire form before any integer amount is parsed, locating any
    /// descendant error ONCE in a single [`DescendantError`] (#237 `613c16b2`).
    pub fn check(&self) -> Result<(), NomError> {
        struct Frame<'a> {
            node: &'a AccountBlockMarshal,
            next: usize,
            idx_in_parent: Option<usize>,
        }

        let check_node = |node: &AccountBlockMarshal, depth: usize| -> Result<(), NomError> {
            check_amount(&node.amount)?;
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
        let mut stack = vec![Frame {
            node: self,
            next: 0,
            idx_in_parent: None,
        }];
        while !stack.is_empty() {
            let depth = stack.len() - 1;
            let top = stack.last_mut().expect("stack non-empty");
            if top.next < top.node.descendant_blocks.len() {
                let idx = top.next;
                let opt = &top.node.descendant_blocks[idx];
                top.next += 1;
                match opt {
                    None => {
                        let leaf = NomError::NullDescendant { index: idx };
                        if depth == 0 {
                            return Err(leaf);
                        }
                        let path = stack.iter().filter_map(|f| f.idx_in_parent).collect();
                        return Err(NomError::Descendant(DescendantError::new(path, leaf)));
                    }
                    Some(child) => {
                        if let Err(leaf) = check_node(child, depth + 1) {
                            let mut path: Vec<usize> =
                                stack.iter().filter_map(|f| f.idx_in_parent).collect();
                            path.push(idx);
                            return Err(NomError::Descendant(DescendantError::new(path, leaf)));
                        }
                        stack.push(Frame {
                            node: child,
                            next: 0,
                            idx_in_parent: Some(idx),
                        });
                    }
                }
            } else {
                stack.pop();
            }
        }
        Ok(())
    }

    pub fn from_nom_marshal_json(&self) -> AccountBlock {
        map_marshal_tree(
            self,
            |ab| {
                let mut nonce = Nonce::ZERO;
                let _ = nonce.unmarshal_text(&ab.nonce);
                build_ab_like!(
                    AccountBlock,
                    ab,
                    amount: string_to_wire_int(&ab.amount),
                    nonce: nonce,
                    descendants: DescendantBlocks::with_capacity(ab.descendant_blocks.len())
                )
            },
            |p, c| {
                if let Some(child) = c {
                    p.descendant_blocks.push(child);
                }
            },
        )
    }

    /// Converts a block read from JSON, whose decoder has checked all but the root's nonce.
    pub(crate) fn into_validated_block(self) -> Result<AccountBlock, NomError> {
        let nonce = self.require_nonce()?;
        let mut block = self.from_nom_marshal_json();
        block.nonce = nonce;
        Ok(block)
    }

    pub fn marshal_json(&self) -> Result<Vec<u8>, NomError> {
        serialize_account_block_marshal_json(self)
    }

    pub fn unmarshal_json(data: &[u8]) -> Result<Self, NomError> {
        parse_account_block_marshal_json(data)
    }
}

// ---------------------------------------------------------------------------
// Depth-guarded serde::Serialize & serde::Deserialize
// ---------------------------------------------------------------------------

fn check_serde_depth<E: serde::ser::Error>(depth: usize) -> Result<(), E> {
    if depth > MAX_SERDE_RECURSION_DEPTH {
        Err(E::custom(format!(
            "descendant block recursion depth exceeds serde limit ({MAX_SERDE_RECURSION_DEPTH}); use marshal_json for deeper trees"
        )))
    } else {
        Ok(())
    }
}

enum BoundedBlock<'a> {
    Block(&'a AccountBlock, usize),
    Marshal(&'a AccountBlockMarshal, usize),
    MarshalNullData(&'a AccountBlockMarshal),
}

/// Serializes a block that has no data as Go serializes one whose `Data` is a nil slice:
/// `"data":null` in place of `"data":""`. Its descendants keep the usual form.
pub struct NullDataAccountBlock<'a>(pub &'a AccountBlockMarshal);

impl Serialize for NullDataAccountBlock<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        BoundedBlock::MarshalNullData(self.0).serialize(serializer)
    }
}

struct BoundedBlockSlice<'a> {
    list: &'a [AccountBlock],
    depth: usize,
}
struct BoundedOptMarshalSlice<'a> {
    list: &'a [Option<AccountBlockMarshal>],
    depth: usize,
}
struct BoundedOptMarshal<'a>(&'a Option<AccountBlockMarshal>, usize);

macro_rules! ser_ab_struct {
    ($s:expr, $ab:expr, $amt:expr, $desc:expr, $data:expr) => {{
        $s.serialize_field("version", &$ab.version)?;
        $s.serialize_field("chainIdentifier", &$ab.chain_identifier)?;
        $s.serialize_field("blockType", &$ab.block_type)?;
        $s.serialize_field("hash", &$ab.hash)?;
        $s.serialize_field("previousHash", &$ab.previous_hash)?;
        $s.serialize_field("height", &$ab.height)?;
        $s.serialize_field("momentumAcknowledged", &$ab.momentum_acknowledged)?;
        $s.serialize_field("address", &$ab.address)?;
        $s.serialize_field("toAddress", &$ab.to_address)?;
        $s.serialize_field("amount", $amt)?;
        $s.serialize_field("tokenStandard", &$ab.token_standard)?;
        $s.serialize_field("fromBlockHash", &$ab.from_block_hash)?;
        $s.serialize_field("descendantBlocks", $desc)?;
        $s.serialize_field("data", $data)?;
        $s.serialize_field("fusedPlasma", &$ab.fused_plasma)?;
        $s.serialize_field("difficulty", &$ab.difficulty)?;
        $s.serialize_field("nonce", &$ab.nonce)?;
        $s.serialize_field("basePlasma", &$ab.base_plasma)?;
        $s.serialize_field("usedPlasma", &$ab.total_plasma)?;
        $s.serialize_field("changesHash", &$ab.changes_hash)?;
        $s.serialize_field("publicKey", &NullableB64Bytes(&$ab.public_key))?;
        $s.serialize_field("signature", &NullableB64Bytes(&$ab.signature))?;
    }};
}

impl Serialize for BoundedBlock<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (name, depth) = match *self {
            Self::Block(_, d) => ("AccountBlock", d),
            Self::Marshal(_, d) => ("AccountBlockMarshal", d),
            Self::MarshalNullData(_) => ("AccountBlockMarshal", 0),
        };
        check_serde_depth(depth)?;
        let mut s = serializer.serialize_struct(name, 22)?;
        match *self {
            Self::Block(ab, d) => ser_ab_struct!(
                s,
                ab,
                &ab.amount.to_dec_string(),
                &BoundedBlockSlice {
                    list: &ab.descendant_blocks,
                    depth: d + 1,
                },
                &B64Bytes(&ab.data)
            ),
            Self::Marshal(ab, d) => ser_ab_struct!(
                s,
                ab,
                &ab.amount,
                &BoundedOptMarshalSlice {
                    list: &ab.descendant_blocks,
                    depth: d + 1,
                },
                &B64Bytes(&ab.data)
            ),
            Self::MarshalNullData(ab) => ser_ab_struct!(
                s,
                ab,
                &ab.amount,
                &BoundedOptMarshalSlice {
                    list: &ab.descendant_blocks,
                    depth: 1,
                },
                &NullableB64Bytes(&ab.data)
            ),
        }
        s.end()
    }
}

impl Serialize for BoundedBlockSlice<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if !self.list.is_empty() {
            check_serde_depth(self.depth)?;
        }
        let mut seq = serializer.serialize_seq(Some(self.list.len()))?;
        for child in self.list {
            seq.serialize_element(&BoundedBlock::Block(child, self.depth))?;
        }
        seq.end()
    }
}

impl Serialize for BoundedOptMarshal<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            None => serializer.serialize_none(),
            Some(block) => BoundedBlock::Marshal(block, self.1).serialize(serializer),
        }
    }
}

impl Serialize for BoundedOptMarshalSlice<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if !self.list.is_empty() {
            check_serde_depth(self.depth)?;
        }
        let mut seq = serializer.serialize_seq(Some(self.list.len()))?;
        for opt in self.list {
            seq.serialize_element(&BoundedOptMarshal(opt, self.depth))?;
        }
        seq.end()
    }
}

impl Serialize for AccountBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        BoundedBlock::Block(self, 0).serialize(serializer)
    }
}

impl Serialize for AccountBlockMarshal {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        BoundedBlock::Marshal(self, 0).serialize(serializer)
    }
}

struct MarshalTarget<'a>(&'a mut AccountBlockMarshal, usize);

impl GoMapTarget for MarshalTarget<'_> {
    const EXPECTING: &'static str = "an AccountBlock JSON object or null";
    fn on_field<'de, A: MapAccess<'de>>(&mut self, key: &str, map: &mut A) -> Result<(), A::Error> {
        let b = &mut *self.0;
        match match_ascii_field(key, AB_JSON_FIELDS) {
            Some(0) => merge_opt(map, &mut b.version),
            Some(1) => merge_opt(map, &mut b.chain_identifier),
            Some(2) => merge_opt(map, &mut b.block_type),
            Some(3) => merge_opt(map, &mut b.hash),
            Some(4) => merge_opt(map, &mut b.previous_hash),
            Some(5) => merge_opt(map, &mut b.height),
            Some(6) => {
                b.momentum_acknowledged = map.next_value::<HashHeight>()?;
                Ok(())
            }
            Some(7) => merge_opt(map, &mut b.address),
            Some(8) => merge_opt(map, &mut b.to_address),
            Some(9) => next_text(map, |text| b.set_amount(text)),
            Some(10) => merge_opt(map, &mut b.token_standard),
            Some(11) => merge_opt(map, &mut b.from_block_hash),
            Some(12) => {
                b.descendant_blocks = map.next_value_seed(DescendantList(self.1 + 1))?;
                Ok(())
            }
            Some(13) => {
                b.data = next_text(map, decode_b64_opt)?;
                Ok(())
            }
            Some(14) => merge_opt(map, &mut b.fused_plasma),
            Some(15) => merge_opt(map, &mut b.difficulty),
            Some(16) => next_text(map, |text| b.set_nonce(text)),
            Some(17) => merge_opt(map, &mut b.base_plasma),
            Some(18) => merge_opt(map, &mut b.total_plasma),
            Some(19) => merge_opt(map, &mut b.changes_hash),
            Some(20) => {
                b.public_key = next_text(map, decode_b64_opt)?;
                Ok(())
            }
            Some(21) => {
                b.signature = next_text(map, decode_b64_opt)?;
                Ok(())
            }
            _ => {
                let _ = map.next_value::<IgnoredAny>()?;
                Ok(())
            }
        }
    }
}

/// Reads a block at the given descendant depth from an object or null.
struct BlockAtDepth(usize);

impl<'de> DeserializeSeed<'de> for BlockAtDepth {
    type Value = AccountBlockMarshal;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if self.0 > MAX_SERDE_RECURSION_DEPTH {
            return Err(serde::de::Error::custom(format!(
                "descendant block recursion depth exceeds serde limit ({MAX_SERDE_RECURSION_DEPTH}); use AccountBlock::unmarshal_json for deeper trees"
            )));
        }
        let mut block = AccountBlockMarshal::empty();
        GoMergeMap(&mut MarshalTarget(&mut block, self.0)).deserialize(deserializer)?;
        Ok(block)
    }
}

/// Reads the descendant with the given index, at the given depth.
struct DescendantElem(usize, usize);

impl<'de> Visitor<'de> for DescendantElem {
    type Value = AccountBlockMarshal;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a descendant AccountBlock object")
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Err(E::custom(NomError::NullDescendant { index: self.0 }))
    }
    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        self.visit_unit()
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let block =
            BlockAtDepth(self.1).deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
        block.require_nonce().map_err(serde::de::Error::custom)?;
        Ok(block)
    }
}

impl<'de> DeserializeSeed<'de> for DescendantElem {
    type Value = AccountBlockMarshal;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

/// Reads the descendants at the given depth from an array or null.
struct DescendantList(usize);

impl<'de> Visitor<'de> for DescendantList {
    type Value = DescendantBlockMarshals;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of descendant AccountBlocks or null")
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(DescendantBlockMarshals::default())
    }
    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        self.visit_unit()
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut list = DescendantBlockMarshals::default();
        while let Some(block) = seq.next_element_seed(DescendantElem(list.len(), self.0))? {
            list.push(Some(block));
        }
        Ok(list)
    }
}

impl<'de> DeserializeSeed<'de> for DescendantList {
    type Value = DescendantBlockMarshals;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Deserialize<'de> for AccountBlockMarshal {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BlockAtDepth(0).deserialize(deserializer)
    }
}

impl<'de> Deserialize<'de> for AccountBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        AccountBlockMarshal::deserialize(deserializer)?
            .into_validated_block()
            .map_err(serde::de::Error::custom)
    }
}
