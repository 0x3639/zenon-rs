//! `MomentumContent`: ordered list of confirmed [`AccountHeader`] entries.
//!
//! 1:1 port of Go `chain/nom/momentum_content.go`.

use std::cmp::Ordering;
use std::ops::{Deref, DerefMut, Index, IndexMut};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zenon_common::types::{
    de_proto_account_header, AccountHeader, AccountHeaderProto, Hash, ADDRESS_SIZE, HASH_SIZE,
};

use crate::account_block::AccountBlock;
use crate::error::NomError;

/// Length of one serialized account header (`AccountHeader::bytes`), laid out as
/// 20 address bytes, 8 big-endian height bytes, then 32 hash bytes — 60 bytes total.
pub const ACCOUNT_BLOCK_HEADER_RAW_LEN: usize = ADDRESS_SIZE + HASH_SIZE + 8;

/// List of account headers confirmed by a momentum.
///
/// [`new_momentum_content`] produces a `MomentumContent` sorted lexicographically by each
/// header's raw 60-byte [`AccountHeader::bytes`] encoding.
///
/// **CRITICAL CONSENSUS RULE**: [`MomentumContent::bytes`] and [`MomentumContent::hash`]
/// serialize and hash headers strictly **in list order WITHOUT sorting** so unsorted-content
/// attacks cannot be masked by hashing. Empty content hashes to `SHA3_256(b"")`, NOT `Hash::ZERO`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MomentumContent(pub Vec<AccountHeader>);

impl MomentumContent {
    /// Creates an empty `MomentumContent`.
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    /// Builds `MomentumContent` for a momentum confirming `blocks`: one header per block,
    /// sorted by the headers' 60-byte raw encoding ([`account_block_header_comparer`]).
    pub fn new(blocks: &[AccountBlock]) -> Self {
        new_momentum_content(blocks)
    }

    /// Builds `MomentumContent` from a slice of `&AccountBlock` references, sorted by raw bytes.
    pub fn from_block_refs(blocks: &[&AccountBlock]) -> Self {
        new_momentum_content_from_refs(blocks)
    }

    /// Converts the content to its protobuf form, preserving list order.
    pub fn to_proto(&self) -> Vec<AccountHeaderProto> {
        self.0.iter().map(AccountHeader::to_proto).collect()
    }

    /// Decodes from protobuf headers, naming the offending index on any malformed entry.
    pub fn from_proto(content: &[AccountHeaderProto]) -> Result<Self, NomError> {
        de_proto_momentum_content(content)
    }

    /// Returns the concatenated 60-byte raw encodings of the headers strictly in list order
    /// (WITHOUT sorting).
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.0.len() * ACCOUNT_BLOCK_HEADER_RAW_LEN);
        for header in &self.0 {
            out.extend_from_slice(&header.bytes());
        }
        out
    }

    /// Returns the FIPS-202 SHA3-256 digest of [`MomentumContent::bytes`], hashed strictly
    /// in list order WITHOUT sorting. Empty content hashes to `SHA3_256(b"")`.
    pub fn hash(&self) -> Hash {
        Hash::new(&self.bytes())
    }

    /// Returns the underlying header slice.
    #[inline]
    pub fn as_slice(&self) -> &[AccountHeader] {
        &self.0
    }

    /// Consumes `self` and returns the underlying `Vec<AccountHeader>`.
    #[inline]
    pub fn into_vec(self) -> Vec<AccountHeader> {
        self.0
    }
}

/// Converts a slice of protobuf headers into [`MomentumContent`], naming the offending index
/// on any malformed address or hash (`nom.DeProtoMomentumContent`).
pub fn de_proto_momentum_content(
    content: &[AccountHeaderProto],
) -> Result<MomentumContent, NomError> {
    let mut list = Vec::with_capacity(content.len());
    for (index, item) in content.iter().enumerate() {
        let header = de_proto_account_header(Some(item)).map_err(|source| {
            NomError::InvalidMomentumContentAt {
                index,
                source: Box::new(source),
            }
        })?;
        list.push(header);
    }
    Ok(MomentumContent(list))
}

/// Builds sorted [`MomentumContent`] from a slice of account blocks (`nom.NewMomentumContent`).
pub fn new_momentum_content(blocks: &[AccountBlock]) -> MomentumContent {
    let mut content: Vec<AccountHeader> = blocks.iter().map(AccountBlock::header).collect();
    content.sort_by(account_block_header_comparer);
    MomentumContent(content)
}

/// Builds sorted [`MomentumContent`] from a slice of `&AccountBlock` references.
pub fn new_momentum_content_from_refs(blocks: &[&AccountBlock]) -> MomentumContent {
    let mut content: Vec<AccountHeader> = blocks.iter().map(|b| b.header()).collect();
    content.sort_by(account_block_header_comparer);
    MomentumContent(content)
}

/// Orders two [`AccountHeader`]s lexicographically by their 60-byte raw encoding
/// (`address[20] || be_u64(height) || hash[32]`), matching Go's `AccountBlockHeaderComparer`.
#[inline]
pub fn account_block_header_comparer(a: &AccountHeader, b: &AccountHeader) -> Ordering {
    a.bytes().cmp(&b.bytes())
}

impl Deref for MomentumContent {
    type Target = [AccountHeader];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for MomentumContent {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl AsRef<[AccountHeader]> for MomentumContent {
    #[inline]
    fn as_ref(&self) -> &[AccountHeader] {
        &self.0
    }
}

impl Index<usize> for MomentumContent {
    type Output = AccountHeader;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        &self.0[index]
    }
}

impl IndexMut<usize> for MomentumContent {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.0[index]
    }
}

impl From<Vec<AccountHeader>> for MomentumContent {
    #[inline]
    fn from(v: Vec<AccountHeader>) -> Self {
        Self(v)
    }
}

impl From<MomentumContent> for Vec<AccountHeader> {
    #[inline]
    fn from(mc: MomentumContent) -> Self {
        mc.0
    }
}

impl FromIterator<AccountHeader> for MomentumContent {
    fn from_iter<I: IntoIterator<Item = AccountHeader>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl IntoIterator for MomentumContent {
    type Item = AccountHeader;
    type IntoIter = std::vec::IntoIter<AccountHeader>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a> IntoIterator for &'a MomentumContent {
    type Item = &'a AccountHeader;
    type IntoIter = std::slice::Iter<'a, AccountHeader>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut MomentumContent {
    type Item = &'a mut AccountHeader;
    type IntoIter = std::slice::IterMut<'a, AccountHeader>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}

impl Serialize for MomentumContent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MomentumContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Match Go `encoding/json`: `null` decodes to empty slice.
        let opt = Option::<Vec<AccountHeader>>::deserialize(deserializer)?;
        Ok(Self(opt.unwrap_or_default()))
    }
}
