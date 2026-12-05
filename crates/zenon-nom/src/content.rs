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

/// Length of one serialized account header (`address[20] || be_u64(height) || hash[32]`).
pub const ACCOUNT_BLOCK_HEADER_RAW_LEN: usize = ADDRESS_SIZE + HASH_SIZE + 8;

/// FIPS-202 `SHA3-256(b"")` — canonical digest for empty `data`, empty `descendant_blocks`,
/// and empty `MomentumContent` (NEVER [`Hash::ZERO`]).
pub(crate) const EMPTY_SHA3: Hash =
    Hash::from_hex_const("a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a");

/// List of account headers confirmed by a momentum.
///
/// **CRITICAL CONSENSUS RULE**: [`MomentumContent::bytes`] and [`MomentumContent::hash`]
/// serialize and hash headers strictly **in list order WITHOUT sorting**.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MomentumContent(pub Vec<AccountHeader>);

impl MomentumContent {
    pub fn empty() -> Self {
        Self(Vec::new())
    }
    pub fn new(blocks: &[AccountBlock]) -> Self {
        new_momentum_content(blocks)
    }
    pub fn from_block_refs(blocks: &[&AccountBlock]) -> Self {
        new_momentum_content_from_refs(blocks)
    }
    pub fn to_proto(&self) -> Vec<AccountHeaderProto> {
        self.0.iter().map(AccountHeader::to_proto).collect()
    }
    pub fn from_proto(content: &[AccountHeaderProto]) -> Result<Self, NomError> {
        de_proto_momentum_content(content)
    }

    /// Concatenated 60-byte raw encodings strictly in list order (WITHOUT sorting).
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.0.len() * ACCOUNT_BLOCK_HEADER_RAW_LEN);
        for header in &self.0 {
            out.extend_from_slice(&header.bytes());
        }
        out
    }

    /// FIPS-202 SHA3-256 digest in list order WITHOUT sorting (`EMPTY_SHA3` if empty).
    pub fn hash(&self) -> Hash {
        const INLINE_CAP: usize = 16;
        if self.0.is_empty() {
            return EMPTY_SHA3;
        }
        if self.0.len() <= INLINE_CAP {
            let mut buf = [0u8; INLINE_CAP * ACCOUNT_BLOCK_HEADER_RAW_LEN];
            for (i, header) in self.0.iter().enumerate() {
                let start = i * ACCOUNT_BLOCK_HEADER_RAW_LEN;
                buf[start..start + ACCOUNT_BLOCK_HEADER_RAW_LEN].copy_from_slice(&header.bytes());
            }
            return Hash::new(&buf[..self.0.len() * ACCOUNT_BLOCK_HEADER_RAW_LEN]);
        }
        Hash::new(&self.bytes())
    }

    #[inline]
    pub fn as_slice(&self) -> &[AccountHeader] {
        &self.0
    }
    #[inline]
    pub fn into_vec(self) -> Vec<AccountHeader> {
        self.0
    }
}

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

pub fn new_momentum_content(blocks: &[AccountBlock]) -> MomentumContent {
    let mut content: Vec<AccountHeader> = blocks.iter().map(AccountBlock::header).collect();
    content.sort_by(account_block_header_comparer);
    MomentumContent(content)
}

pub fn new_momentum_content_from_refs(blocks: &[&AccountBlock]) -> MomentumContent {
    let mut content: Vec<AccountHeader> = blocks.iter().map(|b| b.header()).collect();
    content.sort_by(account_block_header_comparer);
    MomentumContent(content)
}

#[inline]
pub fn account_block_header_comparer(a: &AccountHeader, b: &AccountHeader) -> Ordering {
    a.cmp(b)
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
        Ok(Self(
            Option::<Vec<AccountHeader>>::deserialize(deserializer)?.unwrap_or_default(),
        ))
    }
}
